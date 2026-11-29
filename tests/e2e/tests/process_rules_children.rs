//! One child per run (spec 10.4): every function run gets a new child, started ahead as the slot's
//! spare; what a function leaves running ends with its run; a command leaves the spare alone; and
//! no child outlives a shutdown.

use crate::support;

use std::time::Duration;

use downbeat::InAppClient;
use downbeat_e2e::process_rules::touchy_output;
use downbeat_e2e::{Number, Text, child_pid, definition, leaves_a_task, leaves_a_thread, naps};
use support::{App, Database, SOON, eventually, finished, running};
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
        let app = App::with(&database, &["scheduler", "worker", "--queues", "default=1"], "test");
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
async fn a_command_leaves_the_spare_alone() {
    let slot = OneSlot::start().await;
    let first = slot.child().await;
    let spare = slot.app.one_child_besides(&[first]).await;

    let run = slot.client.start(touchy_output, Text { text: "where".into() }).await.unwrap();
    assert_eq!(slot.finished(run.run_id()).await.status, "succeeded");
    assert_eq!(slot.child().await, spare, "the command neither used nor replaced the spare");
}

#[tokio::test]
async fn no_child_outlives_a_shutdown() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::with(&database, &["scheduler", "worker", "--queues", "default=2"], "test");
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

    let state: String = sqlx::query_scalar("SELECT state FROM downbeat.run WHERE run_id = $1")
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
