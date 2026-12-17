//! What happens when a worker dies or is shut down in the middle of a run.

use crate::support;

use std::time::Duration;

use downbeat::InAppClient;
use downbeat_e2e::*;
use support::{App, Database, SOON, eventually, finished, started_app};

#[tokio::test]
async fn a_run_whose_worker_died_is_taken_back_and_continues_from_its_checkpoint() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let first = App::start(&database);

    let run = client.start(counts, Seconds { seconds: 6 }).await.unwrap();
    let checkpointed = format!(
        "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE finished_at IS NULL AND run_id = '{}' AND checkpoint IS NOT NULL)",
        run.run_id()
    );
    eventually(&database.pool, &checkpointed, Duration::from_secs(20)).await;
    first.kill();
    // A count no call reaches by itself, so only the stored checkpoint can give it.
    sqlx::query("UPDATE downbeat.run SET checkpoint = '100' WHERE run_id = $1")
        .bind(run.run_id())
        .execute(&database.pool)
        .await
        .unwrap();

    let _second = App::start(&database);
    let done = finished(&database.pool, run.run_id(), Duration::from_secs(60)).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!(done.failures, 1, "the lost call is a failed attempt");
    assert_eq!(done.output, Some(serde_json::json!(100)), "the second call continued from the checkpoint");
}

#[tokio::test]
async fn a_shutdown_releases_a_long_run_for_another_worker() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let first = App::start(&database);

    let run = client.start(counts, Seconds { seconds: 6 }).await.unwrap();
    let checkpointed = format!(
        "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE finished_at IS NULL AND run_id = '{}' AND checkpoint IS NOT NULL)",
        run.run_id()
    );
    eventually(&database.pool, &checkpointed, Duration::from_secs(20)).await;
    first.stop();

    let released = format!(
        "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{}' AND status = 'queued' AND interruptions = 1)",
        run.run_id()
    );
    eventually(&database.pool, &released, Duration::from_secs(5)).await;

    let _second = App::start(&database);
    let done = finished(&database.pool, run.run_id(), Duration::from_secs(30)).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!((done.interruptions, done.failures), (1, 0));
}

/// The child processes a worker started: those whose parent it is and that carry the child marker.
fn children_of(pid: u32) -> Vec<u32> {
    let mut children = Vec::new();
    for entry in std::fs::read_dir("/proc").unwrap().flatten() {
        let Ok(child) = entry.file_name().to_string_lossy().parse::<u32>() else { continue };
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{child}/stat")) else { continue };
        // The parent's id is the second field after the command, which is in parentheses.
        let parent = stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().nth(1))
            .and_then(|field| field.parse::<u32>().ok());
        let marked = std::fs::read(format!("/proc/{child}/environ")).is_ok_and(|environ| {
            environ.split(|byte| *byte == 0).any(|variable| variable.starts_with(b"DOWNBEAT_CHILD_FD="))
        });
        if parent == Some(pid) && marked {
            children.push(child);
        }
    }
    children
}

#[tokio::test]
async fn children_are_the_first_to_go_when_memory_runs_out_and_die_with_their_worker() {
    let (_database, client, app) = started_app().await;
    let pid = app.pid();
    // A busy run in each of the two slots, each in a child of its own.
    for n in [60_000, 60_001] {
        client.start(naps, Number { n }).await.unwrap();
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let children = loop {
        let children = children_of(pid);
        if children.len() >= 2 {
            break children;
        }
        assert!(tokio::time::Instant::now() < deadline, "the worker started fewer than two children");
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    for child in &children {
        let score = std::fs::read_to_string(format!("/proc/{child}/oom_score_adj")).unwrap();
        assert_eq!(score.trim(), "1000", "child {child} is not the preferred out-of-memory victim");
    }

    app.kill();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let alive: Vec<&u32> =
            children.iter().filter(|child| std::path::Path::new(&format!("/proc/{child}")).exists()).collect();
        if alive.is_empty() {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "children outlived their worker: {alive:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn a_worker_that_lost_its_fence_stops_and_writes_nothing_more() {
    let (database, client, _app) = started_app().await;

    let run = client.start(counts, Seconds { seconds: 12 }).await.unwrap();
    let id = run.run_id();
    let checkpointed = format!(
        "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE finished_at IS NULL AND run_id = '{id}' AND checkpoint IS NOT NULL)"
    );
    eventually(&database.pool, &checkpointed, Duration::from_secs(20)).await;

    // As if the reaper had given the run to someone else.
    sqlx::query("UPDATE downbeat.run SET fence = fence + 1 WHERE run_id = $1")
        .bind(id)
        .execute(&database.pool)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    let checkpoint_of = || async {
        sqlx::query_scalar::<_, Option<serde_json::Value>>(
            "SELECT checkpoint FROM downbeat.run WHERE finished_at IS NULL AND run_id = $1",
        )
        .bind(id)
        .fetch_one(&database.pool)
        .await
        .unwrap()
    };
    let after_stop = checkpoint_of().await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(checkpoint_of().await, after_stop, "the old holder kept writing");
    let ended: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE finished_at IS NOT NULL AND run_id = $1)")
            .bind(id)
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert!(!ended, "the old holder ended the run");

    // The lease lapses, the reaper takes the run back, and it continues from its checkpoint.
    let done = finished(&database.pool, id, Duration::from_secs(60)).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!(done.failures, 1, "the reaper took the run back as a failed attempt");
}

#[tokio::test]
async fn a_process_removes_its_own_worker_row_when_it_stops() {
    let database = Database::fresh().await;
    let app = App::start(&database);
    eventually(&database.pool, "SELECT EXISTS (SELECT 1 FROM downbeat.worker)", Duration::from_secs(20)).await;
    app.stop();
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.worker").fetch_one(&database.pool).await.unwrap();
    assert_eq!(left, 0, "a stopped process leaves no row that would look alive");
}

#[tokio::test]
async fn a_worker_whose_row_was_removed_adds_it_back_with_its_queues() {
    let database = Database::fresh().await;
    let _app = App::start(&database);
    eventually(&database.pool, "SELECT EXISTS (SELECT 1 FROM downbeat.worker)", SOON).await;
    // Pruning removes the row of a worker it has not seen for a day.
    sqlx::query("DELETE FROM downbeat.worker").execute(&database.pool).await.unwrap();
    eventually(
        &database.pool,
        "SELECT EXISTS (SELECT 1 FROM downbeat.worker WHERE queues = '{\"default\": 2}' AND build <> '')",
        SOON,
    )
    .await;
}
