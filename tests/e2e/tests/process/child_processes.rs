//! Child processes (spec 10.1, 10.3, 10.4): every function run gets a new child, started ahead as
//! the slot's spare and from one dedicated thread; a child serves one run, holds no database
//! connection, and must say it is ready within a minute; a child that exits by itself is a crash.

use crate::support;

use std::collections::BTreeMap;
use std::time::Duration;

use downbeat::InAppClient;
use downbeat_e2e::process_jobs::{starts_a_mapped_link, touchy_output, *};
use downbeat_e2e::runtime_jobs::{records_its_span, *};
use downbeat_e2e::{Number, Text, child_pid, definition, leaves_a_task, leaves_a_thread, naps, *};
use support::{App, Database, SOON, eventually, finished, finished_job, running};
use uuid::Uuid;

/// A worker with one slot, so every run is called in that slot's next child.
struct OneSlot {
    database: Database,
    client: InAppClient,
    app: App,
}

impl OneSlot {
    async fn start() -> OneSlot {
        let database = Database::fresh().await;
        let client = InAppClient::connect(definition, &database.url).await.unwrap();
        let app = App::with(&database, &["server", "worker", "--queues", "default=1"], "test");
        OneSlot { database, client, app }
    }

    /// The id of the child the next run is called in.
    async fn child(&self) -> u32 {
        let run = self.client.start(child_pid, Number { n: 1 }).await.unwrap().run_id();
        let done = self.finished(run).await;
        assert_eq!(done.status, "succeeded", "{}", done.reason);
        u32::try_from(done.output.unwrap().as_u64().unwrap()).unwrap()
    }

    async fn finished(&self, run: Uuid) -> support::Finished {
        finished(&self.database.pool, run, Duration::from_secs(30)).await
    }
}

#[tokio::test]
async fn every_function_run_gets_a_new_child() {
    let slot = OneSlot::start().await;
    let first = slot.child().await;
    let second = slot.child().await;
    let third = slot.child().await;
    assert_ne!(second, first, "the second run had a child of its own");
    assert_ne!(third, second, "and so did the third");
    assert_ne!(third, first);
    assert!(!running(first) && !running(second), "the children of finished runs are gone");
}

#[tokio::test]
async fn the_next_child_is_started_when_a_run_ends_and_takes_the_next_run() {
    let slot = OneSlot::start().await;
    let first = slot.child().await;
    let spare = slot.app.one_child_besides(&[first]).await;
    assert_eq!(slot.child().await, spare, "the next run was called in the spare started after the first");
}

#[tokio::test]
async fn what_a_function_leaves_running_ends_with_its_run() {
    let slot = OneSlot::start().await;
    let task_lines = slot.app.finished_dir.join("task.lines");
    let thread_lines = slot.app.finished_dir.join("thread.lines");

    let task = slot.client.start(leaves_a_task, Text { text: task_lines.display().to_string() }).await.unwrap();
    assert_eq!(slot.finished(task.run_id()).await.status, "succeeded");
    let thread = slot.client.start(leaves_a_thread, Text { text: thread_lines.display().to_string() }).await.unwrap();
    assert_eq!(slot.finished(thread.run_id()).await.status, "succeeded");
    slot.child().await;

    let lines = |file: &std::path::Path| std::fs::read_to_string(file).unwrap_or_default().lines().count();
    let before = (lines(&task_lines), lines(&thread_lines));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!((lines(&task_lines), lines(&thread_lines)), before, "nothing a finished run left still writes");
}

#[tokio::test]
async fn a_program_job_leaves_the_spare_alone() {
    let slot = OneSlot::start().await;
    let first = slot.child().await;
    let spare = slot.app.one_child_besides(&[first]).await;

    let run = slot.client.start(touchy_output, Text { text: "where".into() }).await.unwrap();
    assert_eq!(slot.finished(run.run_id()).await.status, "succeeded");
    assert_eq!(slot.child().await, spare, "the program job neither used nor replaced the spare");
}

#[tokio::test]
async fn no_child_outlives_a_shutdown() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::with(&database, &["server", "worker", "--queues", "default=2"], "test");
    let run = client.start(naps, Number { n: 10_000 }).await.unwrap().run_id();
    eventually(
        &database.pool,
        &format!(
            "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{run}' AND function_started_at IS NOT NULL)"
        ),
        SOON,
    )
    .await;
    // One busy child and the other slot's spare.
    let deadline = tokio::time::Instant::now() + SOON;
    let mut busy = app.children();
    while busy.len() != 2 {
        assert!(tokio::time::Instant::now() < deadline, "not two children: {busy:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
        busy = app.children();
    }
    app.stop();

    let state: String = sqlx::query_scalar("SELECT status FROM downbeat.run WHERE run_id = $1")
        .bind(run)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(state, "queued", "the run was interrupted");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while busy.iter().any(|child| running(*child)) && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let survived: Vec<u32> = busy.into_iter().filter(|child| running(*child)).collect();
    for child in &survived {
        let _ = std::process::Command::new("kill").args(["-KILL", &child.to_string()]).status();
    }
    assert!(survived.is_empty(), "these children outlived the shutdown: {survived:?}");
}

#[tokio::test]
async fn a_child_that_is_not_ready_within_a_minute_is_given_up_on() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app =
        App::with_env(&database, &["server", "worker", "--queues", "default=1"], "test", &[("E2E_CHILD_STALLS", "1")]);

    let run = client.start(echo, Text { text: "never called".into() }).await.unwrap().run_id();
    let given_up = format!(
        "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{run}' AND status = 'queued'
          AND queued_reason LIKE '%did not become ready within a minute%')"
    );
    // The slot's first child takes a minute to be given up on, and the run's own another.
    eventually(&database.pool, &given_up, Duration::from_secs(150)).await;
    let (calls, failures): (i32, i16) = sqlx::query_as("SELECT calls, failures FROM downbeat.run WHERE run_id = $1")
        .bind(run)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!((calls, failures), (0, 0), "the function was never called, and nothing was counted");
}

/// The threads of a running process.
fn threads(pid: u32) -> usize {
    std::fs::read_dir(format!("/proc/{pid}/task")).map_or(0, Iterator::count)
}

#[tokio::test]
async fn an_idle_spare_child_holds_one_thread_until_its_run() {
    let database = Database::fresh().await;
    let app = App::with(&database, &["worker", "--queues", "default=1"], "test");
    let spare = app.one_child_besides(&[]).await;
    // Ready once its runtime is up; a moment more for any thread it would start.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(threads(spare) <= 2, "an idle spare child has {} threads", threads(spare));
}

#[tokio::test]
async fn a_function_runs_on_a_multi_thread_runtime() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::with(&database, &["worker", "--queues", "default=1"], "test");
    let run = client.start(downbeat_e2e::process_jobs::tells_its_runtime, ()).await.unwrap().run_id();
    let ended = finished(&database.pool, run, SOON).await;
    assert_eq!(ended.status, "succeeded", "{ended:?}");
    assert_eq!(ended.output, Some(serde_json::json!({ "text": "MultiThread" })));
}

#[tokio::test]
async fn a_function_does_not_see_the_console_secrets() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let (_provider, _console) = crate::fake_provider::setup(&database, crate::fake_provider::BY_DOMAIN).await;
    let run = client.start(names_its_downbeat_variables, ()).await.unwrap().run_id();
    let ended = finished(&database.pool, run, SOON).await;
    assert_eq!(ended.status, "succeeded", "{ended:?}");
    let seen = ended.output.as_ref().and_then(|output| output["text"].as_str()).unwrap_or_default().to_owned();
    let seen: Vec<&str> = seen.split(',').collect();
    for secret in ["DOWNBEAT_COOKIE_KEY", "DOWNBEAT_OIDC_CLIENT_SECRET"] {
        assert!(!seen.contains(&secret), "the function sees {secret}: {seen:?}");
    }
    for kept in ["DOWNBEAT_DATABASE_URL", "DOWNBEAT_ENVIRONMENT", "DOWNBEAT_OIDC_CLIENT_ID", "DOWNBEAT_CHILD_FD"] {
        assert!(seen.contains(&kept), "the function no longer sees {kept}: {seen:?}");
    }
}

// 3.5: a child that exits with a status of its own while its function runs.
#[tokio::test]
async fn a_child_that_exits_by_itself_fails_the_run_as_a_crash() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(exits_by_itself, ()).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!((done.status.as_str(), done.failed_because.as_deref()), ("failed", Some("crash")), "{}", done.reason);
    assert_eq!(done.calls, 1);
}

/// Kills the processes it holds when dropped, so a failing test leaves none running.
struct Reaper(Vec<u32>);

impl Drop for Reaper {
    fn drop(&mut self) {
        for pid in &self.0 {
            if running(*pid) {
                let _ = std::process::Command::new("kill").args(["-KILL", &pid.to_string()]).status();
            }
        }
    }
}

/// For each thread of `pid`, the processes it started that are still running.
fn children_by_thread(pid: u32) -> BTreeMap<u32, Vec<u32>> {
    let mut by_thread = BTreeMap::new();
    for entry in std::fs::read_dir(format!("/proc/{pid}/task")).unwrap().flatten() {
        let Ok(thread) = entry.file_name().to_string_lossy().parse::<u32>() else { continue };
        let children: Vec<u32> = std::fs::read_to_string(entry.path().join("children"))
            .unwrap_or_default()
            .split_whitespace()
            .filter_map(|child| child.parse().ok())
            .collect();
        if !children.is_empty() {
            by_thread.insert(thread, children);
        }
    }
    by_thread
}

#[tokio::test]
async fn every_process_is_started_from_one_dedicated_thread() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::start(&database);

    let run = client.start(sleeps_a_minute, ()).await.unwrap().run_id();
    eventually(
        &database.pool,
        &format!(
            "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{run}' AND function_started_at IS NOT NULL)"
        ),
        SOON,
    )
    .await;
    // Two spare children (one per slot) and the program job's program.
    let deadline = tokio::time::Instant::now() + SOON;
    let by_thread = loop {
        let by_thread = children_by_thread(app.pid());
        if by_thread.values().map(Vec::len).sum::<usize>() >= 3 {
            break by_thread;
        }
        assert!(tokio::time::Instant::now() < deadline, "fewer than three processes: {by_thread:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let _reaper = Reaper(by_thread.values().flatten().copied().collect());

    assert_eq!(by_thread.len(), 1, "the processes were started from more than one thread: {by_thread:?}");
    let thread = by_thread.keys().next().unwrap();
    let name = std::fs::read_to_string(format!("/proc/{}/task/{thread}/comm", app.pid())).unwrap();
    assert!(name.starts_with("downbeat-spawn"), "they were started from thread '{}'", name.trim());
}

// 10.1: a function runs in a child of the worker, never in the worker's own process.
#[tokio::test]
async fn a_function_runs_in_a_child_of_the_worker() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::with(&database, &["worker", "--queues", "default=1"], "test");

    let run = client.start(child_and_parent, ()).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    let ran: Processes = serde_json::from_value(done.output.unwrap()).unwrap();
    assert_ne!(ran.process, app.pid(), "the function did not run in the worker");
    assert_eq!(ran.parent, app.pid(), "the function ran in the worker's child");
}

// 10.1: a link's adapter is called while the run is prepared, which happens in the worker.
#[tokio::test]
async fn a_link_adapter_runs_in_the_worker() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::with(&database, &["worker", "--queues", "default=1"], "test");

    client.start(starts_a_mapped_link, Number { n: 0 }).await.unwrap();
    let kept = finished_job(&database.pool, "keeps_its_number", SOON).await;
    assert_eq!(kept.status, "succeeded", "{kept:?}");
    let pid = u32::try_from(kept.output.unwrap()["n"].as_u64().unwrap()).unwrap();
    assert_eq!(pid, app.pid(), "the adapter ran in the worker");
}

// 10.3: a child serves one run, so it never runs two functions at once.
#[tokio::test]
async fn a_child_serves_one_run() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::with(&database, &["worker", "--queues", "default=2"], "test");
    let base = std::env::temp_dir().join(format!("spans-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&base).unwrap();

    let mut runs = Vec::new();
    for n in 0..8 {
        let file = base.join(n.to_string()).display().to_string();
        runs.push(client.start(records_its_span, Text { text: file }).await.unwrap().run_id());
    }
    for run in runs {
        let done = finished(&database.pool, run, SOON).await;
        assert_eq!(done.status, "succeeded", "{}", done.reason);
    }
    let mut by_child: BTreeMap<u32, Vec<(u128, u128)>> = BTreeMap::new();
    for n in 0..8 {
        let line = std::fs::read_to_string(base.join(n.to_string())).unwrap();
        let parts: Vec<&str> = line.split(' ').collect();
        by_child
            .entry(parts[0].parse().unwrap())
            .or_default()
            .push((parts[1].parse().unwrap(), parts[2].parse().unwrap()));
    }
    std::fs::remove_dir_all(&base).unwrap();

    assert_eq!(by_child.len(), 8, "each of the eight runs had a child of its own: {by_child:?}");
}

/// The ids of processes holding a connection to the test cluster, read with `ss`: the processes
/// with an established TCP connection to the cluster's port.
fn processes_connected_to_postgres() -> Vec<u32> {
    let url = std::env::var("TESTS_DATABASE_URL").unwrap();
    let port = url.rsplit_once(':').and_then(|(_, rest)| rest.split('/').next()).expect("the URL names a port");
    let listing = std::process::Command::new("ss")
        .args(["-tnpH", "state", "established", "dport", "=", &format!(":{port}")])
        .output()
        .expect("ss runs");
    String::from_utf8_lossy(&listing.stdout)
        .lines()
        .flat_map(|line| line.split("pid=").skip(1).filter_map(|rest| rest.split(',').next()?.parse().ok()))
        .collect()
}

// 10.3: a child never touches the engine's tables, shown at the operating-system level: while a
// child runs a function, it holds no connection to Postgres, though the worker that started it
// does (which shows the check sees connections).
#[tokio::test]
async fn a_child_holds_no_database_connection_while_its_function_runs() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::with(&database, &["worker", "--queues", "default=1"], "test");
    let run = client.start(naps, Number { n: 4000 }).await.unwrap().run_id();
    eventually(
        &database.pool,
        &format!("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{run}' AND calls > 0)"),
        SOON,
    )
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    let children = std::process::Command::new("pgrep").args(["-P", &app.pid().to_string()]).output().unwrap();
    let children: Vec<u32> =
        String::from_utf8_lossy(&children.stdout).lines().filter_map(|line| line.trim().parse().ok()).collect();
    assert!(!children.is_empty(), "the worker has a child");
    let connected = processes_connected_to_postgres();
    assert!(connected.contains(&app.pid()), "the worker's own connections are seen: {connected:?}");
    for child in &children {
        assert!(!connected.contains(child), "child {child} holds a database connection: {connected:?}");
    }
    assert_eq!(finished(&database.pool, run, SOON).await.status, "succeeded");
}
