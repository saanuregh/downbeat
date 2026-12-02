//! What every end-to-end test needs: a fresh database, the product running as real processes, and
//! a way to wait for a run to finish.

#![allow(dead_code, unreachable_pub)]

pub mod console;

use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::Duration;

use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

pub const SOON: Duration = Duration::from_secs(20);

/// The latest odd date on or before this one: the latest date of the test product's `odd_days`
/// rule, such as `dated_child`'s default date for today (the test product's zone is UTC).
pub fn latest_odd_on_or_before(mut day: chrono::NaiveDate) -> chrono::NaiveDate {
    use chrono::Datelike as _;
    while day.day().is_multiple_of(2) {
        day = day.pred_opt().unwrap();
    }
    day
}

/// A free local port that no other test in this process has been given.
///
/// Asking the OS for port 0 and passing the number on is racy: the port is free again the moment
/// the probe closes, and a test running alongside may be handed the same one before the program
/// it starts binds it. So each test process walks its own range, and each candidate is checked
/// free before use. The ranges stay below 32768, where Linux starts handing out ports for
/// outgoing connections, so no connection made meanwhile can take the port either.
pub fn free_port() -> u16 {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let base = 20_000 + (std::process::id() % 120) * 100;
    for _ in 0..100 {
        let candidate = u16::try_from(base + NEXT.fetch_add(1, Ordering::Relaxed) % 100).unwrap();
        if std::net::TcpListener::bind(("127.0.0.1", candidate)).is_ok() {
            return candidate;
        }
    }
    panic!("no free port in 127.0.0.1:{base}..{}; something else holds the whole range", base + 100);
}

/// Runs `command` until it exits, with a time limit, panicking with `stuck` past it; its exit
/// status and what it wrote to standard error.
pub fn run_to_exit(mut command: Command, stuck: &str) -> (ExitStatus, String) {
    let mut process =
        command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().expect("the test app starts");
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(status) = process.try_wait().unwrap() {
            break status;
        }
        if std::time::Instant::now() > deadline {
            let _ = process.kill();
            let _ = process.wait();
            panic!("{stuck}");
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let mut stderr = String::new();
    std::io::Read::read_to_string(&mut process.stderr.take().unwrap(), &mut stderr).unwrap();
    (status, stderr)
}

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
         SELECT gen_random_uuid(), $1, 'default', coalesce($3, (random() * 10)::int), now(), 'program', chain_id,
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
        "UPDATE downbeat.run SET state = 'running', starts = 1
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
        "UPDATE downbeat.run SET state = 'running', starts = 1, lease_owner = 'serving',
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
                                           starts, status, skipped_because, failed_because, reason, started_at, finished_at)
         SELECT gen_random_uuid(), first_job, 'default', 0, started_at, 'program', chain_id, started_at, 1,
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

/// The test product, running as one process with the roles asked for.
pub struct App {
    process: Child,
    /// Where its `on_event` writes a file for each finished run and event.
    pub finished_dir: std::path::PathBuf,
}

impl App {
    /// `scheduler worker --queues default=2` in environment `test`.
    pub fn start(database: &Database) -> App {
        App::with(database, &["scheduler", "worker", "--queues", "default=2"], "test")
    }

    pub fn with(database: &Database, args: &[&str], environment: &str) -> App {
        App::with_env(database, args, environment, &[])
    }

    /// The same, with extra environment variables for the test product.
    pub fn with_env(database: &Database, args: &[&str], environment: &str, env: &[(&str, &str)]) -> App {
        App::spawn(database, args, environment, env, false)
    }

    /// The same as `with`, writing what it logs to a file that `wait_until_logged` reads, instead
    /// of to the test's output.
    pub fn logging(database: &Database, args: &[&str], environment: &str) -> App {
        App::spawn(database, args, environment, &[], true)
    }

    fn spawn(database: &Database, args: &[&str], environment: &str, env: &[(&str, &str)], to_file: bool) -> App {
        let finished_dir = std::env::temp_dir().join(format!("finished-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&finished_dir).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_e2e-app"));
        command
            .args(args)
            .envs(env.iter().copied())
            .env(downbeat_e2e::FINISHED_DIR, &finished_dir)
            .env("DOWNBEAT_DATABASE_URL", &database.url)
            .env("DOWNBEAT_ENVIRONMENT", environment)
            .env("RUST_LOG", "warn,downbeat=info")
            .stdin(Stdio::null());
        if to_file {
            // Beside the finished-run files, which `on_event` names by run id or audit id.
            command.stderr(std::fs::File::create(finished_dir.join("app.log")).unwrap());
        }
        let process = command.spawn().expect("the test app starts");
        App { process, finished_dir }
    }

    /// Waits until a process started with `logging` has logged `text`, such as "scheduler started".
    pub async fn wait_until_logged(&self, text: &str) {
        let deadline = tokio::time::Instant::now() + SOON;
        loop {
            let log = std::fs::read_to_string(self.finished_dir.join("app.log")).unwrap_or_default();
            if log.contains(text) {
                return;
            }
            assert!(tokio::time::Instant::now() < deadline, "the app never logged {text:?}:\n{log}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    pub fn pid(&self) -> u32 {
        self.process.id()
    }

    /// The processes it started that are still running (not zombies waiting to be reaped).
    pub fn children(&self) -> Vec<u32> {
        let Ok(threads) = std::fs::read_dir(format!("/proc/{}/task", self.pid())) else { return Vec::new() };
        threads
            .flatten()
            .filter_map(|thread| std::fs::read_to_string(thread.path().join("children")).ok())
            .flat_map(|children| children.split_whitespace().filter_map(|child| child.parse().ok()).collect::<Vec<_>>())
            .filter(|child| running(*child))
            .collect()
    }

    /// Waits until exactly one of its running children is not in `other_than`, and returns it.
    pub async fn one_child_besides(&self, other_than: &[u32]) -> u32 {
        let deadline = tokio::time::Instant::now() + SOON;
        loop {
            let children: Vec<u32> = self.children().into_iter().filter(|child| !other_than.contains(child)).collect();
            if let [child] = children[..] {
                return child;
            }
            assert!(tokio::time::Instant::now() < deadline, "children besides {other_than:?}: {children:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Sends SIGTERM and waits for the process to stop.
    pub fn stop(mut self) {
        let pid = self.process.id().to_string();
        Command::new("kill").args(["-TERM", &pid]).status().unwrap();
        let _ = self.process.wait();
    }

    /// Kills the process outright, as a crash or a lost machine would.
    pub fn kill(mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
        let _ = std::fs::remove_dir_all(&self.finished_dir);
    }
}

/// Whether a process runs: it exists and is not a zombie waiting to be reaped.
pub fn running(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .is_ok_and(|stat| stat.rsplit_once(')').is_some_and(|(_, rest)| !rest.trim_start().starts_with('Z')))
}

/// The test product with the control API on a free local port, and a client for it.
pub async fn with_api(database: &Database) -> (App, downbeat_client::Client) {
    let (app, client, _) = with_api_at(database).await;
    (app, client)
}

/// The test product with the control API trusting the callers in this TOML (its `audience` is
/// `test`). Returns the app and the API's base URL.
pub async fn with_callers(database: &Database, callers: &str) -> (App, String) {
    let port = free_port();
    let listen = format!("127.0.0.1:{port}");
    let file = std::env::temp_dir().join(format!("callers-{}.toml", Uuid::new_v4()));
    std::fs::write(&file, callers).unwrap();
    let path = file.display().to_string();
    let app = App::with(
        database,
        &["scheduler", "worker", "--queues", "default=2", "--listen", &listen, "--callers", &path],
        "test",
    );
    let base = format!("http://{listen}");
    let deadline = tokio::time::Instant::now() + SOON;
    while reqwest::get(format!("{base}/healthz")).await.is_err() {
        assert!(tokio::time::Instant::now() < deadline, "the API did not come up");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    (app, base)
}

/// The same, with the API's address.
pub async fn with_api_at(database: &Database) -> (App, downbeat_client::Client, String) {
    with_api_in(database, "test").await
}

/// The test product with the control API, in this environment (`schedules` turns on the
/// every-second schedule).
pub async fn with_api_in(database: &Database, environment: &str) -> (App, downbeat_client::Client, String) {
    let port = free_port();
    let listen = format!("127.0.0.1:{port}");
    let app = App::with(
        database,
        &["scheduler", "worker", "--queues", "default=2", "--local", "--listen", &listen],
        environment,
    );
    let deadline = tokio::time::Instant::now() + SOON;
    loop {
        match downbeat_client::Client::builder(&format!("http://{listen}")).local().connect().await {
            Ok(client) => return (app, client, listen),
            Err(error) => {
                assert!(tokio::time::Instant::now() < deadline, "the API did not come up: {error}");
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    }
}

/// The test product as a scheduler with the `--local` API and no worker, so runs stay queued.
pub async fn without_worker(database: &Database) -> (App, downbeat_client::Client) {
    let (app, client, _) = without_worker_in(database, "test", &[]).await;
    (app, client)
}

/// The same, in this environment and with extra environment variables for the test product, with
/// the API's base URL.
pub async fn without_worker_in(
    database: &Database,
    environment: &str,
    env: &[(&str, &str)],
) -> (App, downbeat_client::Client, String) {
    let listen = format!("127.0.0.1:{}", free_port());
    let base = format!("http://{listen}");
    let app = App::with_env(database, &["scheduler", "--local", "--listen", &listen], environment, env);
    let deadline = tokio::time::Instant::now() + SOON;
    loop {
        match downbeat_client::Client::builder(&base).local().connect().await {
            Ok(client) => return (app, client, base),
            Err(error) => {
                assert!(tokio::time::Instant::now() < deadline, "the API did not come up: {error}");
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    }
}

/// A finished run, as the tests look at it.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Finished {
    pub run_id: Uuid,
    pub job_name: String,
    pub chain_id: Uuid,
    pub status: String,
    pub reason: String,
    pub skipped_because: Option<String>,
    pub failed_because: Option<String>,
    pub output: Option<Value>,
    pub failures: i16,
    pub interruptions: i16,
    pub starts: i32,
    pub started_by: String,
    pub stderr_tail: Option<String>,
}

/// Waits until the run is in the history.
pub async fn finished(pool: &PgPool, run_id: Uuid, within: Duration) -> Finished {
    let deadline = tokio::time::Instant::now() + within;
    loop {
        let row: Option<Finished> = sqlx::query_as("SELECT * FROM downbeat.run_history WHERE run_id = $1")
            .bind(run_id)
            .fetch_optional(pool)
            .await
            .unwrap();
        if let Some(row) = row {
            return row;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "run {run_id} did not finish within {within:?}: {:?}",
            unfinished(pool, run_id).await
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Waits until a run of this job has finished, and returns the first one.
pub async fn finished_job(pool: &PgPool, job: &str, within: Duration) -> Finished {
    let deadline = tokio::time::Instant::now() + within;
    loop {
        let row: Option<Finished> =
            sqlx::query_as("SELECT * FROM downbeat.run_history WHERE job_name = $1 ORDER BY finished_at LIMIT 1")
                .bind(job)
                .fetch_optional(pool)
                .await
                .unwrap();
        if let Some(row) = row {
            return row;
        }
        assert!(tokio::time::Instant::now() < deadline, "no run of {job} finished within {within:?}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Waits until a condition on the database holds.
pub async fn eventually(pool: &PgPool, sql: &str, within: Duration) {
    let deadline = tokio::time::Instant::now() + within;
    loop {
        let holds: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).fetch_one(pool).await.unwrap();
        if holds {
            return;
        }
        assert!(tokio::time::Instant::now() < deadline, "`{sql}` did not hold within {within:?}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn unfinished(pool: &PgPool, run_id: Uuid) -> Option<(String, Option<String>, Option<String>)> {
    sqlx::query_as("SELECT state, queued_because, queued_reason FROM downbeat.run WHERE run_id = $1")
        .bind(run_id)
        .fetch_optional(pool)
        .await
        .unwrap()
}

/// A trusted caller signing its own requests, without the client's retries, so a test sees each
/// HTTP answer as it is.
pub struct Signer {
    pub base: String,
    pub caller: String,
    pub audience: String,
    pub key: downbeat_api::PrivateKey,
    pub scope: downbeat_api::Scope,
}

impl Signer {
    /// The `--local` caller, which administers everything.
    pub fn local(base: &str) -> Signer {
        Signer {
            base: base.to_owned(),
            caller: "local".into(),
            audience: downbeat_api::DEVELOPMENT_AUDIENCE.into(),
            key: downbeat_api::development_key(),
            scope: downbeat_api::Scope::Administer,
        }
    }

    /// A fresh token for one request.
    pub fn token(&self, method: &str, path: &str, body: &[u8]) -> String {
        let binding = downbeat_api::RequestBinding { method, path_and_query: path, body };
        let claims = downbeat_api::Claims::for_request(
            &self.caller,
            &self.caller,
            &self.audience,
            self.scope,
            binding,
            chrono::Utc::now().timestamp(),
        );
        downbeat_api::sign(&self.key, &claims)
    }

    /// Sends a request with a fresh token.
    pub async fn send(&self, method: &str, path: &str, body: &[u8]) -> reqwest::Response {
        self.send_with(method, path, body, &self.token(method, path, body)).await
    }

    /// Sends a request with the token given, such as one used before.
    pub async fn send_with(&self, method: &str, path: &str, body: &[u8], token: &str) -> reqwest::Response {
        reqwest::Client::new()
            .request(reqwest::Method::from_bytes(method.as_bytes()).unwrap(), format!("{}{path}", self.base))
            .bearer_auth(token)
            .header("content-type", "application/json")
            .body(body.to_vec())
            .send()
            .await
            .unwrap()
    }

    pub async fn get<T: serde::de::DeserializeOwned>(&self, path: &str) -> T {
        let response = self.send("GET", path, b"").await;
        assert_eq!(response.status(), 200, "GET {path}");
        response.json().await.unwrap()
    }

    pub async fn post<T: serde::de::DeserializeOwned>(&self, path: &str, body: &serde_json::Value) -> T {
        self.send_json("POST", path, body).await
    }

    pub async fn put<T: serde::de::DeserializeOwned>(&self, path: &str, body: &serde_json::Value) -> T {
        self.send_json("PUT", path, body).await
    }

    async fn send_json<T: serde::de::DeserializeOwned>(&self, method: &str, path: &str, body: &serde_json::Value) -> T {
        let response = self.send(method, path, &serde_json::to_vec(body).unwrap()).await;
        assert!(response.status().is_success(), "{method} {path}: {}", response.status());
        response.json().await.unwrap()
    }
}

/// The console binary `mise-tasks/test-rust` builds, in the nearest folder above the test's own
/// executable that holds it: how deep test executables sit depends on the Cargo version.
pub fn console_binary() -> std::path::PathBuf {
    let test = std::env::current_exe().unwrap();
    test.ancestors()
        .map(|folder| folder.join("downbeat-console"))
        .find(|path| path.is_file())
        .expect("the console binary is built; run the tests with mise-tasks/test-rust")
}

/// A running console process, stopped when dropped.
pub struct Console(pub Child);

impl Drop for Console {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A console in `--local` mode in front of the scheduler at `scheduler` (`host:port`), once it
/// answers. It stops when this is dropped.
pub struct LocalConsole {
    pub base: String,
    pub port: u16,
    _process: Console,
}

pub async fn local_console(scheduler: &str) -> LocalConsole {
    let port = free_port();
    let base = format!("http://127.0.0.1:{port}");
    let process = Command::new(console_binary())
        .args(["--local", "--scheduler", &format!("http://{scheduler}"), "--listen", &format!("127.0.0.1:{port}")])
        .env_remove("DOWNBEAT_CONSOLE_DATABASE_URL")
        .env("RUST_LOG", "warn")
        .stdin(Stdio::null())
        .spawn()
        .expect("the console starts");
    let console = LocalConsole { base, port, _process: Console(process) };
    let deadline = tokio::time::Instant::now() + SOON;
    while reqwest::get(format!("{}/api/me", console.base)).await.is_err() {
        assert!(tokio::time::Instant::now() < deadline, "the console did not come up");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    console
}

/// Runs the test app with these arguments in the `test` environment, to its end: whether it
/// succeeded, and what it printed on standard output and error.
pub fn e2e_app(args: &[&str]) -> (bool, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_e2e-app"))
        .args(args)
        .env("DOWNBEAT_ENVIRONMENT", "test")
        .env("RUST_LOG", "warn")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let printed = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    (output.status.success(), printed)
}
