//! Child processes: every function run gets a new child, started once its
//! slot has claimed the run and from one dedicated thread; a child serves one run, holds no
//! database connection, and must say it is ready within a minute; a child that exits by itself is
//! a crash.

use crate::support;

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use downbeat::InAppClient;
use downbeat_e2e::process_tasks::{starts_a_mapped_link, *};
use downbeat_e2e::runtime_tasks::{records_its_span, *};
use downbeat_e2e::{Number, Text, child_pid, definition, leaves_a_thread, leaves_a_tokio_task, naps, *};
use support::{App, Database, SOON, eventually, finished, finished_task, gone_within, running, started_app, until_run};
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
        let app =
            App::with_env(&database, &["server", "worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "default=1")]);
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
async fn an_idle_slot_has_no_child_until_it_claims_a_run() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::with_env(&database, &["worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "default=2")]);
    eventually(&database.pool, "SELECT EXISTS (SELECT 1 FROM downbeat.worker)", SOON).await;
    // Long enough for a child started with the slots to show.
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(app.children(), Vec::<u32>::new(), "idle slots started child processes");

    let run = client.start(child_pid, Number { n: 1 }).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    let child = u32::try_from(done.output.unwrap().as_u64().unwrap()).unwrap();
    assert_ne!(child, app.pid(), "the function ran in a child");

    let deadline = tokio::time::Instant::now() + SOON;
    while !app.children().is_empty() {
        assert!(tokio::time::Instant::now() < deadline, "children after the run: {:?}", app.children());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(app.children(), Vec::<u32>::new(), "the slot started a child after its run");
}

#[tokio::test]
async fn what_a_function_leaves_running_ends_with_its_run() {
    let slot = OneSlot::start().await;
    let tokio_task_lines = slot.app.finished_dir.join("tokio_task.lines");
    let thread_lines = slot.app.finished_dir.join("thread.lines");

    let tokio_task =
        slot.client.start(leaves_a_tokio_task, Text { text: tokio_task_lines.display().to_string() }).await.unwrap();
    assert_eq!(slot.finished(tokio_task.run_id()).await.status, "succeeded");
    let thread = slot.client.start(leaves_a_thread, Text { text: thread_lines.display().to_string() }).await.unwrap();
    assert_eq!(slot.finished(thread.run_id()).await.status, "succeeded");
    slot.child().await;

    let lines = |file: &std::path::Path| std::fs::read_to_string(file).unwrap_or_default().lines().count();
    let before = (lines(&tokio_task_lines), lines(&thread_lines));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!((lines(&tokio_task_lines), lines(&thread_lines)), before, "nothing a finished run left still writes");
}

#[tokio::test]
async fn no_child_outlives_a_shutdown() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::with_env(&database, &["server", "worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "default=2")]);
    let run = client.start(naps, Number { n: 10_000 }).await.unwrap().run_id();
    until_run(&database.pool, run, "function_started_at IS NOT NULL").await;
    // The busy run's child; the idle slot has none.
    let deadline = tokio::time::Instant::now() + SOON;
    let mut busy = app.children();
    while busy.len() != 1 {
        assert!(tokio::time::Instant::now() < deadline, "not one child: {busy:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
        busy = app.children();
    }
    app.stop();

    let state: String = sqlx::query_scalar("SELECT status FROM downbeat.run WHERE finished_at IS NULL AND run_id = $1")
        .bind(run)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(state, "queued", "the run was interrupted");
    let survived = gone_within(&busy, Duration::from_secs(2)).await;
    assert!(survived.is_empty(), "these children outlived the shutdown: {survived:?}");
}

#[tokio::test]
async fn a_child_that_is_not_ready_within_a_minute_is_given_up_on() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::with_env(
        &database,
        &["server", "worker"],
        ScheduleGroup::Base,
        &[("DOWNBEAT_QUEUES", "default=1"), ("E2E_CHILD_STALLS", "1")],
    );

    let run = client.start(echo, Text { text: "never called".into() }).await.unwrap().run_id();
    until_run(&database.pool, run, "status = 'queued' AND reason LIKE '%did not become ready within%'").await;
    let (calls, failures): (i32, i32) =
        sqlx::query_as("SELECT calls, failures FROM downbeat.run WHERE finished_at IS NULL AND run_id = $1")
            .bind(run)
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!((calls, failures), (0, 0), "the function was never called, and nothing was counted");
}

#[tokio::test]
async fn a_function_runs_on_a_multi_thread_runtime() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::with_env(&database, &["worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "default=1")]);
    let run = client.start(downbeat_e2e::process_tasks::tells_its_runtime, ()).await.unwrap().run_id();
    let ended = finished(&database.pool, run, SOON).await;
    assert_eq!(ended.status, "succeeded", "{ended:?}");
    assert_eq!(ended.output, Some(serde_json::json!({ "text": "MultiThread" })));
}

#[tokio::test]
async fn a_function_sees_only_allowed_downbeat_variables() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let api_keys = format!("billing={}", "0".repeat(64));
    let _app = App::with_env(
        &database,
        &["worker"],
        ScheduleGroup::Base,
        &[
            ("DOWNBEAT_QUEUES", "default=1"),
            ("DOWNBEAT_API_KEYS", &api_keys),
            ("DOWNBEAT_API_KEY", "secret-key"),
            ("DOWNBEAT_LOG_FORMAT", "json"),
            ("DOWNBEAT_BUILD", "test-build"),
        ],
    );
    let run = client.start(names_its_downbeat_variables, ()).await.unwrap().run_id();
    let ended = finished(&database.pool, run, SOON).await;
    assert_eq!(ended.status, "succeeded", "{ended:?}");
    let seen = ended.output.as_ref().and_then(|output| output["text"].as_str()).unwrap_or_default().to_owned();
    let seen: Vec<&str> = seen.split(',').collect();
    assert_eq!(
        seen,
        vec!["DOWNBEAT_BUILD", "DOWNBEAT_CHILD_FD", "DOWNBEAT_LOG_FORMAT"],
        "unexpected DOWNBEAT_* variables in child: {seen:?}",
    );
}

// A task never starts another task, so an InAppClient refuses to connect inside one, even to a
// database it could reach.
#[tokio::test]
async fn a_function_cannot_connect_an_in_app_client() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::with_env(&database, &["worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "default=1")]);
    let run = client.start(connects_an_in_app_client, Text { text: database.url.clone() }).await.unwrap().run_id();
    let ended = finished(&database.pool, run, SOON).await;
    assert_eq!(ended.status, "succeeded", "{ended:?}");
    let refusal = ended.output.as_ref().and_then(|output| output["text"].as_str()).unwrap_or_default();
    assert!(refusal.contains("cannot connect inside a task"), "the refusal says why: {refusal}");
}

// 3.5: a child that exits with a status of its own while its function runs.
#[tokio::test]
async fn a_child_that_exits_by_itself_fails_the_run_as_a_crash() {
    let (database, client, _app) = started_app().await;

    let run = client.start(exits_by_itself, ()).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!((done.status.as_str(), done.failed_because.as_deref()), ("failed", Some("crash")), "{}", done.reason);
    assert_eq!(done.calls, 1);
}

// A child that dies by itself takes what its run started with it.
#[tokio::test]
async fn a_child_that_dies_by_itself_takes_its_helper_with_it() {
    let (database, client, app) = started_app().await;
    let pid_file = app.finished_dir.join("helper.pid");

    let run = client
        .start(leaves_a_helper_then_aborts, Text { text: pid_file.display().to_string() })
        .await
        .unwrap()
        .run_id();
    let done = finished(&database.pool, run, SOON).await;
    let helper: u32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
    let _reaper = Reaper(vec![helper]);
    assert_eq!((done.status.as_str(), done.failed_because.as_deref()), ("failed", Some("crash")), "{}", done.reason);

    let left = gone_within(&[helper], SOON).await;
    assert!(left.is_empty(), "the helper {helper} outlived its crashed child");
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
    let (_database, client, app) = started_app().await;

    client.start(sleeps_a_minute, ()).await.unwrap();
    client.start(naps, Number { n: 60_000 }).await.unwrap();
    // Each run's child, one in each slot.
    let deadline = tokio::time::Instant::now() + SOON;
    let by_thread = loop {
        let by_thread = children_by_thread(app.pid());
        if by_thread.values().map(Vec::len).sum::<usize>() >= 2 {
            break by_thread;
        }
        assert!(tokio::time::Instant::now() < deadline, "fewer than two processes: {by_thread:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let _reaper = Reaper(by_thread.values().flatten().copied().collect());

    assert_eq!(by_thread.len(), 1, "the processes were started from more than one thread: {by_thread:?}");
    let thread = by_thread.keys().next().unwrap();
    let name = std::fs::read_to_string(format!("/proc/{}/task/{thread}/comm", app.pid())).unwrap();
    assert!(name.starts_with("downbeat-spawn"), "they were started from thread '{}'", name.trim());
}

// A function runs in a child of the worker, never in the worker's own process.
#[tokio::test]
async fn a_function_runs_in_a_child_of_the_worker() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::with_env(&database, &["worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "default=1")]);

    let run = client.start(child_and_parent, ()).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    let ran: Processes = serde_json::from_value(done.output.unwrap()).unwrap();
    assert_ne!(ran.process, app.pid(), "the function did not run in the worker");
    assert_eq!(ran.parent, app.pid(), "the function ran in the worker's child");
}

// A link's adapter is called while the run is prepared, which happens in the worker.
#[tokio::test]
async fn a_link_adapter_runs_in_the_worker() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::with_env(&database, &["worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "default=1")]);

    client.start(starts_a_mapped_link, Number { n: 0 }).await.unwrap();
    let kept = finished_task(&database.pool, "keeps_its_number", SOON).await;
    assert_eq!(kept.status, "succeeded", "{kept:?}");
    let pid = u32::try_from(kept.output.unwrap()["n"].as_u64().unwrap()).unwrap();
    assert_eq!(pid, app.pid(), "the adapter ran in the worker");
}

// A child serves one run, so it never runs two functions at once.
#[tokio::test]
async fn a_child_serves_one_run() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::with_env(&database, &["worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "default=2")]);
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
    let children: BTreeSet<u32> = (0..8)
        .map(|n| std::fs::read_to_string(base.join(n.to_string())).unwrap().split(' ').next().unwrap().parse().unwrap())
        .collect();
    std::fs::remove_dir_all(&base).unwrap();

    assert_eq!(children.len(), 8, "each of the eight runs had a child of its own: {children:?}");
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

// A child never touches the engine's tables, shown at the operating-system level: while a
// child runs a function, it holds no connection to Postgres.
#[tokio::test]
async fn a_child_holds_no_database_connection_while_its_function_runs() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::with_env(&database, &["worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "default=1")]);
    let _test_connection = database.pool.acquire().await.unwrap();
    let run = client.start(naps, Number { n: 4000 }).await.unwrap().run_id();
    until_run(&database.pool, run, "calls > 0").await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    let children = std::process::Command::new("pgrep").args(["-P", &app.pid().to_string()]).output().unwrap();
    let children: Vec<u32> =
        String::from_utf8_lossy(&children.stdout).lines().filter_map(|line| line.trim().parse().ok()).collect();
    assert!(!children.is_empty(), "the worker has a child");
    let connected = processes_connected_to_postgres();
    // The worker cannot be inspected (it is not dumpable), so this test's own connection shows that
    // the check sees connections.
    assert!(connected.contains(&std::process::id()), "this test's own connection is seen: {connected:?}");
    for child in &children {
        assert!(!connected.contains(child), "child {child} holds a database connection: {connected:?}");
    }
    assert_eq!(finished(&database.pool, run, SOON).await.status, "succeeded");
}

// Task code runs as the same user as its worker, so the worker must not let it read the
// worker's environment, which holds the database password, through /proc.
#[tokio::test]
async fn no_process_can_read_the_workers_environment() {
    let database = Database::fresh().await;
    let app = App::with_env(&database, &["worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "default=1")]);
    eventually(&database.pool, "SELECT EXISTS (SELECT 1 FROM downbeat.worker)", SOON).await;
    let read = std::fs::read(format!("/proc/{}/environ", app.pid()));
    assert_eq!(
        read.map(|_| "read").map_err(|error| error.kind()),
        Err(std::io::ErrorKind::PermissionDenied),
        "the worker's environment could be read"
    );
}

// A deploy replaces the binary on disk while the old worker drains; its runs still get children,
// started from the binary the worker runs.
#[tokio::test]
async fn a_worker_whose_binary_was_replaced_still_starts_children() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("binary-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let binary = dir.join("e2e-app");
    let original = std::path::Path::new(env!("CARGO_BIN_EXE_e2e-app"));
    if std::fs::hard_link(original, &binary).is_err() {
        std::fs::copy(original, &binary).unwrap();
    }
    let _app = App::from_binary(&binary, &database, &["worker"], &[("DOWNBEAT_QUEUES", "default=1")]);
    eventually(&database.pool, "SELECT EXISTS (SELECT 1 FROM downbeat.worker)", SOON).await;
    let replacement = dir.join("e2e-app.new");
    std::fs::copy(original, &replacement).unwrap();
    std::fs::rename(&replacement, &binary).unwrap();

    let run = client.start(echo, Text { text: "after the deploy".into() }).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(done.status, "succeeded", "{}", done.reason);
}

#[tokio::test]
async fn a_message_the_worker_cannot_read_fails_the_run_saying_so() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::with_env(&database, &["worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "default=1")]);
    let run = client.start(sends_a_broken_message, ()).await.unwrap().run_id();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!((done.status.as_str(), done.failed_because.as_deref()), ("failed", Some("crash")), "{}", done.reason);
    assert!(done.reason.contains("could not read"), "the reason names the broken message: {}", done.reason);
    assert!(!done.reason.contains("signal"), "the worker's own kill is not the cause: {}", done.reason);
}

// systemd's default stop sends SIGTERM to every process of the service, children included; the
// worker decides how its runs stop, so a child carries on.
#[tokio::test]
async fn a_child_lives_through_a_sigterm_meant_for_its_worker() {
    let slot = OneSlot::start().await;
    let run = slot.client.start(naps, Number { n: 3000 }).await.unwrap().run_id();
    eventually(
        &slot.database.pool,
        &format!(
            "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE finished_at IS NULL AND run_id = '{run}' AND calls > 0)"
        ),
        SOON,
    )
    .await;
    let children = slot.app.children();
    assert!(!children.is_empty(), "the run has a child");
    for child in &children {
        std::process::Command::new("kill").args(["-TERM", &child.to_string()]).status().unwrap();
    }
    let done = slot.finished(run).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!(done.failures, 0);
}

#[tokio::test]
async fn a_cancel_while_the_child_starts_ends_the_run_before_its_function_is_called() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    // Ready after 1.7 s, inside the test product's two seconds; the cancel is seen at the first
    // heartbeat, a second after the claim.
    let _app = App::with_env(
        &database,
        &["worker"],
        ScheduleGroup::Base,
        &[("DOWNBEAT_QUEUES", "default=1"), ("E2E_CHILD_STARTS_SLOWLY_MS", "1700")],
    );
    let run = client.start(echo, Text { text: "never called".into() }).await.unwrap().run_id();
    until_run(&database.pool, run, "status = 'running'").await;
    sqlx::query("UPDATE downbeat.run SET cancel_requested_by = 'test' WHERE run_id = $1")
        .bind(run)
        .execute(&database.pool)
        .await
        .unwrap();
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "cancelled", "{}", done.reason);
    assert_eq!(done.calls, 0, "the function was never called");
}

#[test]
fn invalid_child_socket_descriptors_are_rejected_cleanly() {
    for bad in ["-1", "0", "1", "2", "3", "4", "999", "not-a-fd"] {
        let (ok, output) = support::e2e_app_with(&[], &[("DOWNBEAT_CHILD_FD", bad)]);
        assert!(!ok, "DOWNBEAT_CHILD_FD={bad} should fail: {output}");
        assert!(output.contains("downbeat child:"), "DOWNBEAT_CHILD_FD={bad}: {output}");
    }
}
