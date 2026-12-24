//! Requests join queued work: the same-work and turn keys, what a join keeps, idempotency keys, and
//! the requests that never join.

use crate::support;

use downbeat::rpc::methods;
use downbeat::rpc::types::{Done, RunStatus, RunsQuery};
use downbeat::{InAppClient, Started};
use downbeat_e2e::*;
use jiff::{SignedDuration, Timestamp};
use sha2::{Digest, Sha256};
use support::rpc::{fresh_local_rpc, input, local_rpc, local_rpc_in, local_rpc_with};
use support::schedules::{calendar_run, fire_today, firing, register};
use support::{Database, SOON, finished, utc_today};
use uuid::Uuid;

fn sha256(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

async fn keys(database: &Database, run: Uuid) -> (Option<String>, Option<String>) {
    sqlx::query_as("SELECT input_hash, turn_key FROM downbeat.run WHERE finished_at IS NULL AND run_id = $1")
        .bind(run)
        .fetch_one(&database.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn the_turn_key_of_each_limit_is_exact() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();

    let day = downbeat::date!("2030-01-07");
    let default = client.start(echo, Text { text: "turn".into() }).for_date(day).await.unwrap().run_id();
    let account = AccountWork { account: "acme".into(), seconds: 1 };
    let one_at_a_time_per = client.start(per_account, account).await.unwrap().run_id();

    assert_eq!(keys(&database, default).await.1, Some(format!("echo@2030-01-07:{}", sha256(r#"{"text":"turn"}"#))));
    assert_eq!(keys(&database, one_at_a_time_per).await.1.as_deref(), Some(r#"per_account:account="acme""#));
}

#[tokio::test]
async fn a_request_for_work_already_queued_joins_it() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();

    let input = Text { text: "once".into() };
    let first = client.start(echo, input.clone()).await.unwrap();
    assert!(matches!(first, Started::New(_)));
    let (input_hash, _) = keys(&database, first.run_id()).await;
    assert_eq!(input_hash, Some(sha256(r#"{"text":"once"}"#)));
    assert_eq!(client.start(echo, input).await.unwrap(), Started::Joined(first.run_id()));
    let (runs, chains): (i64, i64) =
        sqlx::query_as("SELECT (SELECT count(*) FROM downbeat.run), (SELECT count(*) FROM downbeat.chain)")
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!((runs, chains), (1, 1), "a join leaves no new chain");

    let other = client.start(echo, Text { text: "different".into() }).await.unwrap();
    assert!(matches!(other, Started::New(id) if id != first.run_id()));
}

#[tokio::test]
async fn a_join_keeps_the_higher_priority_the_later_due_time_and_the_later_expiry() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let input = Text { text: "merged".into() };
    let run = client.start(echo, input.clone()).await.unwrap().run_id();

    for (queued, due_in_minutes, due_after_minutes) in [("a later", 60, 50), ("an earlier", -60, -1)] {
        sqlx::query(
            "UPDATE downbeat.run SET priority = 9, due_at = now() + make_interval(mins => $2),
                    expires_at = now() + interval '2 hours' WHERE run_id = $1",
        )
        .bind(run)
        .bind(due_in_minutes)
        .execute(&database.pool)
        .await
        .unwrap();
        assert_eq!(client.start(echo, input.clone()).await.unwrap(), Started::Joined(run));
        let kept: (i16, bool, bool) = sqlx::query_as(
            "SELECT priority, due_at > now() + make_interval(mins => $2), expires_at > now() + interval '23 hours'
               FROM downbeat.run WHERE run_id = $1",
        )
        .bind(run)
        .bind(due_after_minutes)
        .fetch_one(&database.pool)
        .await
        .unwrap();
        assert_eq!(kept, (9, true, true), "joining a run with {queued} due time");
    }
}

#[tokio::test]
async fn joining_a_not_before_parked_run_preserves_run_at_and_queued_because() {
    let database = Database::fresh().await;
    register(&database.pool, ScheduleGroup::Firing).await;
    fire_today(&database.pool, "has_a_schedule_window_at_midnight_without_a_window").await;
    // As a worker leaves a run it sent back to wait for its date's not_before.
    sqlx::query(
        "UPDATE downbeat.run
            SET run_at = now() + interval '1 hour', queued_because = 'scheduled_later',
                reason = 'Waiting until not_before.'
          WHERE task_name = 'has_a_schedule_window'",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    let waiting = "SELECT run_id, run_at > now(), queued_because, reason
                     FROM downbeat.run WHERE finished_at IS NULL AND task_name = 'has_a_schedule_window' ORDER BY run_id";
    let (run, later, because, reason): (Uuid, bool, Option<String>, Option<String>) =
        sqlx::query_as(waiting).fetch_one(&database.pool).await.unwrap();
    assert!(later, "the run waits");
    assert_eq!(because.as_deref(), Some("scheduled_later"));
    assert_eq!(reason.as_deref(), Some("Waiting until not_before."));

    let client = InAppClient::connect(firing, &database.url).await.unwrap();
    let joined =
        client.start(downbeat_e2e::scheduling_tasks::has_a_schedule_window, ()).for_date(utc_today()).await.unwrap();
    assert_eq!(joined, Started::Joined(run));
    let (_, later, because, reason): (Uuid, bool, Option<String>, Option<String>) =
        sqlx::query_as(waiting).fetch_one(&database.pool).await.unwrap();
    assert!(later, "joining a not_before-parked run preserves its run_at");
    assert_eq!(because.as_deref(), Some("scheduled_later"));
    assert_eq!(reason.as_deref(), Some("Waiting until not_before."));

    // A deliberate ignore_conditions start bypasses `.not_before` as a separate immediate run.
    let deliberate = client
        .start(downbeat_e2e::scheduling_tasks::has_a_schedule_window, ())
        .for_date(utc_today())
        .ignore_conditions()
        .await
        .unwrap();
    assert!(matches!(deliberate, Started::New(id) if id != run), "{deliberate:?}");
}

#[tokio::test]
async fn an_idempotency_key_returns_the_first_run() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();

    let first = client.start(echo, Text { text: "a".into() }).idempotency_key("order-1").await.unwrap();
    let again = client.start(echo, Text { text: "a".into() }).idempotency_key("order-1").await.unwrap();
    assert!(matches!(first, Started::New(_)), "{first:?}");
    assert_eq!(again, Started::Repeated(first.run_id()), "a repeat says it is one, rather than joining the queued run");
}

// A scheduled request that joins is not a run. The calendar shows its occurrence as the run it
// joined, with that run's own status; no run list, chain, latest run, report or on_event sees
// it; and it goes after two days.
#[tokio::test]
async fn a_joined_scheduled_request_shows_only_in_the_calendar_and_goes_after_two_days() {
    let database = Database::fresh().await;
    database.hold("ticker").await;
    // Started by hand first, so the held run has a day to start: a scheduled run expires after one
    // interval, and the reaper could end it between two occurrences. A join keeps the later expiry.
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let held = client.start(ticker, ()).await.unwrap().run_id();
    let rpc = local_rpc_in(&database, ScheduleGroup::Ticker).await;

    // Each second the schedule asks for the same work again, and joins the one held run.
    let joined = "SELECT count(*) >= 2 FROM downbeat.occurrence_without_run WHERE schedule = 'ticker'";
    support::eventually(&database.pool, joined, SOON).await;
    let (only, chain): (Uuid, Uuid) =
        sqlx::query_as("SELECT run_id, chain_id FROM downbeat.run WHERE finished_at IS NULL AND task_name = 'ticker'")
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!(only, held, "every occurrence joined the run started by hand");
    let requests: Vec<(jiff_sqlx::Timestamp, Uuid)> = sqlx::query_as(
        "SELECT due_at, run_id FROM downbeat.occurrence_without_run WHERE schedule = 'ticker' ORDER BY due_at",
    )
    .fetch_all(&database.pool)
    .await
    .unwrap();
    let requests: Vec<(Timestamp, Uuid)> = requests.into_iter().map(|(at, id)| (at.to_jiff(), id)).collect();
    assert!(requests.iter().all(|(_, run_id)| *run_id == held), "each names the run it joined: {requests:?}");
    let in_history: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM downbeat.run WHERE finished_at IS NOT NULL AND skipped_because = 'joined'",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!(in_history, 0, "a joined request is not a finished run, so on_event never gets it");
    let delivered: Vec<_> = std::fs::read_dir(&rpc.app.finished_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .filter(|name| !name.to_string_lossy().starts_with("event-"))
        .collect();
    assert!(delivered.is_empty(), "no finished run was delivered: {delivered:?}");

    let (due_at, _) = requests[0];
    let run = calendar_run(&rpc, "ticker", due_at).await;
    assert_eq!((run.run_id, run.status), (held, RunStatus::Queued), "{run:?}");
    assert!(run.reason.starts_with("Joined run "), "{run:?}");

    let listed = rpc.call(methods::RunsList(RunsQuery::new().task("ticker"))).await;
    assert!(listed.items.iter().all(|run| run.run_id == held), "the runs list shows only the held run: {listed:?}");
    let chain = rpc.call(methods::ChainsGet { id: chain }).await;
    let shown: Vec<Uuid> = chain.nodes.iter().flat_map(|node| node.runs.iter().map(|run| run.run_id)).collect();
    assert_eq!(shown, vec![held], "the chain shows only the held run: {chain:?}");
    let task = rpc.call(methods::TasksGet { name: "ticker".into() }).await;
    assert!(task.last_run.is_none(), "nothing of ticker has finished: {:?}", task.last_run);
    let day_report = rpc.call(methods::ReportGet { days: Some(1) }).await;
    let skipped: i64 = day_report
        .tasks
        .iter()
        .filter(|task| task.task == "ticker")
        .flat_map(|task| &task.days)
        .map(|day| day.skipped)
        .sum();
    assert_eq!(skipped, 0, "the report counts no joined request");

    sqlx::query("UPDATE downbeat.occurrence_without_run SET recorded_at = now() - interval '3 days'")
        .execute(&database.pool)
        .await
        .unwrap();
    downbeat::measure::prune(&database.pool, definition()).await.unwrap();
    let left: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM downbeat.occurrence_without_run WHERE recorded_at < now() - interval '2 days'",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!(left, 0, "joined requests go after two days");
}

#[tokio::test]
async fn each_deliberate_request_creates_a_run_instead_of_joining() {
    let database = Database::fresh().await;
    for task in ["echo", "rehearses"] {
        database.hold(task).await;
    }
    let rpc = local_rpc(&database).await;
    let same = || input(&Text { text: "same".into() });

    for task in ["echo", "rehearses"] {
        let first = rpc.start_task_with(task, same()).await;
        let again = rpc.start_task_with(task, same()).await;
        assert_eq!(again, Started::Joined(first.run_id()), "a plain request for {task} joins");
    }
    let later = Timestamp::now() + SignedDuration::from_hours(1);
    let deliberate = [
        ("rehearses", "dry_run", same().dry_run()),
        ("echo", "without_children", same().without_children()),
        ("echo", "ignore_conditions", same().ignore_conditions()),
        ("echo", "wait_until", same().wait_until(later)),
        ("echo", "timeout_seconds", same().timeout(std::time::Duration::from_secs(30))),
    ];
    for (task, flag, request) in deliberate {
        let started = rpc.start_task_with(task, request).await;
        assert!(!matches!(started, Started::Joined(_)), "{task} with {flag} joined queued work: {started:?}");
    }
    let runs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM downbeat.run WHERE finished_at IS NULL AND task_name IN ('echo', 'rehearses')",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!(runs, 2 + 5, "each deliberate request made its own run");
}

#[tokio::test]
async fn a_retry_or_an_even_if_queued_start_never_joins_queued_work() {
    let (database, rpc) = fresh_local_rpc().await;
    let again = || input(&Text { text: "again".into() });
    let first = rpc.start_task_with("echo", again()).await.run_id();
    finished(&database.pool, first, SOON).await;

    database.hold("echo").await;
    let queued = rpc.start_task_with("echo", again()).await;
    assert!(!matches!(queued, Started::Joined(_)), "{queued:?}");
    let retried: Done = rpc.call(methods::RunsRetry { id: first }).await;
    let retried = retried.run_id.expect("a retry names the run it created");
    let started = rpc.start_task_with("echo", again().even_if_queued()).await;
    assert!(!matches!(started, Started::Joined(_)), "{started:?}");
    let created = std::collections::BTreeSet::from([queued.run_id(), retried, started.run_id()]);
    assert_eq!(created.len(), 3, "{created:?}");
    let queued_runs: i64 =
        sqlx::query_scalar("SELECT count(*) FROM downbeat.run WHERE finished_at IS NULL AND task_name = 'echo'")
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!(queued_runs, 3, "the queued run, the retry and the start");
}

// A worker sees the cancel at its next heartbeat and then gives the function its `time_to_stop`, so
// the run stays unfinished for a while.
#[tokio::test]
async fn a_start_after_a_cancel_does_not_join_the_run_being_stopped() {
    let database = Database::fresh().await;
    let rpc = local_rpc_with(&database, &["server"], ScheduleGroup::Firing, &[]).await;
    for (task, calls) in [("waits_for_the_next_time", 1), ("echo", 0)] {
        let request = || match task {
            "echo" => input(Text { text: "same work".into() }),
            _ => input(()).for_date(utc_today()),
        };
        let stopping = rpc.start_task_with(task, request()).await.run_id();
        // As its worker holds it: its function called, or its program still being prepared.
        sqlx::query(
            "UPDATE downbeat.run SET status = 'running', lease_owner = 'w', calls = $2,
                    lease_expires_at = now() + interval '3 minutes',
                    function_started_at = CASE WHEN $2 > 0 THEN now() END
              WHERE run_id = $1",
        )
        .bind(stopping)
        .bind(calls)
        .execute(&database.pool)
        .await
        .unwrap();
        let _: Done = rpc.call(methods::RunsCancel { id: stopping }).await;

        let again = rpc.start_task_with(task, request()).await;

        assert!(matches!(again, Started::New(_)), "{task}: {again:?} while {stopping} stops");
    }
}

#[tokio::test]
async fn joining_a_preparing_running_run_preserves_its_run_at_and_leaves_queued_because_null() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let input = Text { text: "preparing".into() };
    let run = client.start(echo, input.clone()).await.unwrap().run_id();
    // Simulate a worker that just claimed the run and is inside prepare() (`calls = 0`), with
    // `run_at` slightly in the future so an incoming join has `EXCLUDED.run_at < r.run_at`.
    sqlx::query(
        "UPDATE downbeat.run
            SET status = 'running', lease_owner = 'w', lease_expires_at = now() + interval '1 minute',
                run_at = now() + interval '10 seconds', queued_because = NULL, reason = 'preparing'
          WHERE run_id = $1",
    )
    .bind(run)
    .execute(&database.pool)
    .await
    .unwrap();
    let before_run_at: jiff_sqlx::Timestamp = sqlx::query_scalar("SELECT run_at FROM downbeat.run WHERE run_id = $1")
        .bind(run)
        .fetch_one(&database.pool)
        .await
        .unwrap();

    let joined = client.start(echo, input).await.unwrap();
    assert_eq!(joined, Started::Joined(run));

    let (after_run_at, queued_because, reason): (jiff_sqlx::Timestamp, Option<String>, Option<String>) =
        sqlx::query_as("SELECT run_at, queued_because, reason FROM downbeat.run WHERE run_id = $1")
            .bind(run)
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!(after_run_at.to_jiff(), before_run_at.to_jiff(), "running row's run_at stays untouched");
    assert_eq!(queued_because, None, "running row never gets queued_because overwritten");
    assert_eq!(reason.as_deref(), Some("preparing"), "running row's reason stays untouched");
}
