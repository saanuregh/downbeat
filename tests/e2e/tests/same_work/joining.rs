//! Requests join queued work: the same-work and turn keys, what a join keeps, idempotency keys, and
//! the requests that never join.

use crate::support;

use std::time::Duration;

use chrono::{DateTime, Utc};
use downbeat::rpc::types::{CalendarDay, ChainView, Done, JobView, Page, Report, RunStatus, RunView, RunsQuery};
use downbeat::rpc::{Client, Request};
use downbeat::{InAppClient, Started};
use downbeat_e2e::*;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use support::rpc::{Start, input, keyed_rpc_with_callers, local_rpc, local_rpc_in, new_key};
use support::{App, Database, SOON, finished};
use uuid::Uuid;

fn sha256(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

async fn keys(database: &Database, run: Uuid) -> (Option<String>, Option<String>) {
    sqlx::query_as("SELECT input_hash, turn_key FROM downbeat.run WHERE run_id = $1")
        .bind(run)
        .fetch_one(&database.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn the_same_work_is_the_job_and_the_input_hash() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();

    let run = client.start(echo, Text { text: "hashed".into() }).await.unwrap().run_id();
    let (input_hash, _) = keys(&database, run).await;
    assert_eq!(input_hash, Some(sha256(r#"{"text":"hashed"}"#)));
    let joined = client.start(echo, Text { text: "hashed".into() }).await.unwrap().run_id();
    assert_eq!(joined, run, "the same job and input hash is the same work");
}

#[tokio::test]
async fn a_join_leaves_no_new_chain() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();

    let first = client.start(echo, Text { text: "once".into() }).await.unwrap().run_id();
    let second = client.start(echo, Text { text: "once".into() }).await.unwrap().run_id();
    assert_eq!(second, first, "the second start joined the first");
    let (runs, chains): (i64, i64) =
        sqlx::query_as("SELECT (SELECT count(*) FROM downbeat.run), (SELECT count(*) FROM downbeat.chain)")
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!((runs, chains), (1, 1));
}

#[tokio::test]
async fn the_turn_key_of_each_policy_is_exact() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();

    let default = client.start(echo, Text { text: "turn".into() }).await.unwrap().run_id();
    let one_at_a_time = client.start(single, Seconds { seconds: 1 }).await.unwrap().run_id();
    let account = AccountWork { account: "acme".into(), seconds: 1 };
    let one_per = client.start(per_account, account).await.unwrap().run_id();

    assert_eq!(keys(&database, default).await.1, Some(format!("echo:{}", sha256(r#"{"text":"turn"}"#))));
    assert_eq!(keys(&database, one_at_a_time).await.1.as_deref(), Some("single:*"));
    assert_eq!(keys(&database, one_per).await.1.as_deref(), Some(r#"per_account:account="acme""#));
}

#[tokio::test]
async fn one_idempotency_key_used_by_two_callers_starts_two_runs() {
    let database = Database::fresh().await;
    let (bob_key, bob_hash) = new_key();
    let rpc =
        keyed_rpc_with_callers(&database, &format!("[[caller]]\nname = \"bob\"\nkey_sha256 = \"{bob_hash}\"\n")).await;
    database.hold("echo").await;
    let bob = Client::new(&rpc.base, bob_key);

    let by_alice = rpc.start("echo", &Text { text: "alice".into() }).idempotency_key("shared").send().await.unwrap();
    let by_bob = Start::job(&bob, "echo", &Text { text: "bob".into() }).idempotency_key("shared").send().await.unwrap();
    assert!(matches!((by_alice, by_bob), (Started::New(_), Started::New(_))), "{by_alice:?} {by_bob:?}");
    assert_ne!(by_alice.run_id(), by_bob.run_id());

    let again = rpc.start("echo", &Text { text: "alice".into() }).idempotency_key("shared").send().await.unwrap();
    assert_eq!(again, Started::Repeated(by_alice.run_id()), "the same caller's key is still claimed");
}

/// The queued run's priority, whether its due time is still about an hour ahead, and whether its
/// expiry is still about two hours ahead (null when it has none).
async fn kept_values(pool: &PgPool, run: Uuid) -> (i16, bool, Option<bool>) {
    sqlx::query_as(
        "SELECT priority, due_at > now() + interval '50 minutes',
                expires_at > now() + interval '110 minutes'
           FROM downbeat.run WHERE run_id = $1",
    )
    .bind(run)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// Gives a queued run a high priority, a due time an hour ahead and an expiry two hours ahead.
async fn raise(pool: &PgPool, run: Uuid) {
    sqlx::query(
        "UPDATE downbeat.run SET priority = 9, due_at = now() + interval '1 hour', expires_at = now() + interval '2 hours'
          WHERE run_id = $1",
    )
    .bind(run)
    .execute(pool)
    .await
    .unwrap();
}

// Rule 5.2: a plain request that joins keeps the queued run's higher priority and later due time.
#[tokio::test]
async fn a_plain_request_that_joins_keeps_the_higher_priority_and_the_later_due_time() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let input = Text { text: "raised".into() };
    let first = client.start(echo, input.clone()).await.unwrap().run_id();
    raise(&database.pool, first).await;

    assert_eq!(client.start(echo, input).await.unwrap(), Started::Joined(first));
    let (priority, later_due, expiry) = kept_values(&database.pool, first).await;
    assert_eq!(priority, 9, "the join kept the greater priority");
    assert!(later_due, "the join kept the later due time");
    assert_eq!(expiry, None, "a request that never expires lifts the expiry");
}

// Rule 5.2: a scheduled request with a smaller priority, an earlier due time and an earlier
// expiry joins without lowering any of them.
#[tokio::test]
async fn a_scheduled_request_that_joins_lowers_neither_priority_nor_due_time_nor_expiry() {
    let database = Database::fresh().await;
    downbeat::measure::register_schedules(&database.pool, definition(), "schedules").await.unwrap();
    let fire = || downbeat::measure::fire_due_schedules(&database.pool, definition(), "schedules");
    tokio::time::sleep(Duration::from_millis(1100)).await;
    fire().await.unwrap();
    let first: Uuid = sqlx::query_scalar("SELECT run_id FROM downbeat.run WHERE job_name = 'ticker'")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    raise(&database.pool, first).await;

    tokio::time::sleep(Duration::from_millis(1100)).await;
    fire().await.unwrap();
    let (runs, joins): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM downbeat.run WHERE job_name = 'ticker'),
                (SELECT count(*) FROM downbeat.joined_request WHERE schedule = 'ticker' AND joined_run_id = $1)",
    )
    .bind(first)
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!((runs, joins), (1, 1), "the second occurrence joined the queued run");
    assert_eq!(kept_values(&database.pool, first).await, (9, true, Some(true)));
}

#[tokio::test]
async fn a_scheduled_run_that_joins_keeps_the_later_expiry() {
    let database = Database::fresh().await;
    database.hold("ticker").await;
    downbeat::measure::register_schedules(&database.pool, definition(), "schedules").await.unwrap();
    let fire = || downbeat::measure::fire_due_schedules(&database.pool, definition(), "schedules");
    let expiry = || async {
        sqlx::query_as::<_, (i64, Option<DateTime<Utc>>)>(
            "SELECT count(*), max(expires_at) FROM downbeat.run WHERE job_name = 'ticker'",
        )
        .fetch_one(&database.pool)
        .await
        .unwrap()
    };

    tokio::time::sleep(Duration::from_millis(1100)).await;
    fire().await.unwrap();
    let (runs, first) = expiry().await;
    assert_eq!(runs, 1);
    let first = first.expect("an `every` schedule's run expires");
    tokio::time::sleep(Duration::from_millis(1100)).await;
    fire().await.unwrap();

    let (runs, joined) = expiry().await;
    assert_eq!(runs, 1, "the second occurrence joined the queued run");
    let joined = joined.expect("both had an expiry, so the join keeps one");
    assert!(joined > first, "the join kept {joined}, not the later expiry; the first was {first}");
    let joins: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.joined_request WHERE schedule = 'ticker'")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(joins, 1);
}

#[tokio::test]
async fn a_request_for_work_already_queued_joins_it() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();

    let input = Text { text: "once".into() };
    let first = client.start(echo, input.clone()).await.unwrap();
    let second = client.start(echo, input.clone()).await.unwrap();
    assert!(matches!(first, Started::New(_)));
    assert_eq!(second, Started::Joined(first.run_id()));

    let deliberate = client.start(echo, input).even_if_queued().await.unwrap();
    assert!(matches!(deliberate, Started::New(id) if id != first.run_id()));

    let other = client.start(echo, Text { text: "different".into() }).await.unwrap();
    assert!(matches!(other, Started::New(id) if id != first.run_id()));
}

#[tokio::test]
async fn an_idempotency_key_returns_the_first_run() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();

    let first = client.start(echo, Text { text: "a".into() }).idempotency_key("order-1").await.unwrap();
    let again =
        client.start(echo, Text { text: "a".into() }).idempotency_key("order-1").even_if_queued().await.unwrap();
    assert!(matches!(first, Started::New(_)), "{first:?}");
    assert_eq!(again, Started::Repeated(first.run_id()), "a repeat says it is one");
}

#[tokio::test]
async fn a_start_a_job_made_on_an_earlier_attempt_answers_repeated() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(starts_then_fails, ()).await.unwrap().run_id();
    let output = finished(&database.pool, run, SOON).await.output.unwrap();
    let answer = output["text"].as_str().unwrap();
    assert!(answer.starts_with("Repeated("), "{answer}");
    let echoes: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM downbeat.run WHERE job_name = 'echo')
              + (SELECT count(*) FROM downbeat.run_history WHERE job_name = 'echo')",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!(echoes, 1, "both attempts' starts made one run");
}

// Rule 5.5: a scheduled request that joins is not a run. The calendar shows its occurrence as
// skipped, pointing at the run it joined; no run list, chain, latest run, report or on_event sees
// it; and it goes after two days.
#[tokio::test]
async fn a_joined_scheduled_request_shows_only_in_the_calendar_and_goes_after_two_days() {
    let database = Database::fresh().await;
    database.hold("ticker").await;
    let rpc = local_rpc_in(&database, "schedules").await;

    // Each second the schedule asks for the same work again, and joins the one held run.
    let joined = "SELECT count(*) >= 2 FROM downbeat.joined_request WHERE schedule = 'ticker'";
    support::eventually(&database.pool, joined, SOON).await;
    let (held, chain): (Uuid, Uuid) =
        sqlx::query_as("SELECT run_id, chain_id FROM downbeat.run WHERE job_name = 'ticker'")
            .fetch_one(&database.pool)
            .await
            .unwrap();
    let requests: Vec<(DateTime<Utc>, Uuid)> = sqlx::query_as(
        "SELECT due_at, joined_run_id FROM downbeat.joined_request WHERE schedule = 'ticker' ORDER BY due_at",
    )
    .fetch_all(&database.pool)
    .await
    .unwrap();
    assert!(
        requests.iter().all(|(_, joined_run_id)| *joined_run_id == held),
        "each names the run it joined: {requests:?}"
    );
    let in_history: i64 =
        sqlx::query_scalar("SELECT count(*) FROM downbeat.run_history WHERE skipped_because = 'joined'")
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
    let calendar = rpc.call::<CalendarDay>(Request::CalendarGet { date: Some(due_at.date_naive()) }).await;
    let entry = calendar
        .entries
        .iter()
        .find(|entry| entry.schedule == "ticker" && entry.at == due_at)
        .expect("the occurrence is on the calendar");
    let run = entry.run.as_ref().expect("the calendar shows where the occurrence went");
    assert_eq!((run.run_id, run.status), (held, RunStatus::Skipped), "{run:?}");
    assert!(run.reason.starts_with("Joined run "), "{run:?}");

    let listed = rpc.call::<Page<RunView>>(Request::RunsList(RunsQuery::new().job("ticker"))).await;
    assert!(listed.items.iter().all(|run| run.run_id == held), "the runs list shows only the held run: {listed:?}");
    let chain = rpc.call::<ChainView>(Request::ChainsGet { id: chain }).await;
    let shown: Vec<Uuid> = chain.nodes.iter().flat_map(|node| node.runs.iter().map(|run| run.run_id)).collect();
    assert_eq!(shown, vec![held], "the chain shows only the held run: {chain:?}");
    let job = rpc.call::<JobView>(Request::JobsGet { name: "ticker".into() }).await;
    assert!(job.last_run.is_none(), "nothing of ticker has finished: {:?}", job.last_run);
    let day_report = rpc.call::<Report>(Request::ReportGet { days: Some(1) }).await;
    let skipped: i64 =
        day_report.jobs.iter().filter(|job| job.job == "ticker").flat_map(|job| &job.days).map(|day| day.skipped).sum();
    assert_eq!(skipped, 0, "the report counts no joined request");

    sqlx::query("UPDATE downbeat.joined_request SET joined_at = now() - interval '3 days'")
        .execute(&database.pool)
        .await
        .unwrap();
    downbeat::measure::prune(&database.pool, definition()).await.unwrap();
    let left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM downbeat.joined_request WHERE joined_at < now() - interval '2 days'")
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!(left, 0, "joined requests go after two days");
}

#[tokio::test]
async fn a_join_keeps_the_later_due_time_and_the_looser_expiry() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let input = Text { text: "merged".into() };
    let first = client.start(echo, input.clone()).await.unwrap().run_id();
    sqlx::query("UPDATE downbeat.run SET due_at = now() - interval '1 hour', expires_at = now() + interval '1 hour' WHERE run_id = $1")
        .bind(first)
        .execute(&database.pool)
        .await
        .unwrap();

    let joined = client.start(echo, input).await.unwrap();
    assert_eq!(joined, Started::Joined(first));
    let (later_due, expiry): (bool, Option<chrono::DateTime<chrono::Utc>>) =
        sqlx::query_as("SELECT due_at > now() - interval '1 minute', expires_at FROM downbeat.run WHERE run_id = $1")
            .bind(first)
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert!(later_due, "the join's later due time wins");
    assert_eq!(expiry, None, "a request that never expires lifts the expiry");
}

#[tokio::test]
async fn a_job_that_starts_work_already_queued_joins_it() {
    let database = Database::fresh().await;
    database.hold("echo").await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let queued = client.start(echo, Text { text: "started by asha".into() }).await.unwrap().run_id();
    let _app = App::start(&database);

    let starter_run = client.start(starter, Text { text: "asha".into() }).await.unwrap().run_id();
    let done = finished(&database.pool, starter_run, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!(done.output, Some(serde_json::json!({ "text": queued.to_string() })), "run.start joined the queued run");
    let echo_runs: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run WHERE job_name = 'echo'")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(echo_runs, 1);
}

#[tokio::test]
async fn each_deliberate_request_creates_a_run_instead_of_joining() {
    let database = Database::fresh().await;
    for job in ["echo", "rehearses"] {
        database.hold(job).await;
    }
    let rpc = local_rpc(&database).await;
    let same = || input(&Text { text: "same".into() });

    for job in ["echo", "rehearses"] {
        let first = rpc.start_job_with(job, same()).await;
        let again = rpc.start_job_with(job, same()).await;
        assert_eq!(again, Started::Joined(first.run_id()), "a plain request for {job} joins");
    }
    let not_before = chrono::Utc::now() + chrono::TimeDelta::hours(1);
    let deliberate = [
        ("rehearses", "dry_run", same().dry_run()),
        ("echo", "without_children", same().without_children()),
        ("echo", "ignore_conditions", same().ignore_conditions()),
        ("echo", "not_before", same().not_before(not_before)),
        ("echo", "timeout_seconds", same().timeout(std::time::Duration::from_secs(30))),
    ];
    for (job, flag, request) in deliberate {
        let started = rpc.start_job_with(job, request).await;
        assert!(!matches!(started, Started::Joined(_)), "{job} with {flag} joined queued work: {started:?}");
    }
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run WHERE job_name IN ('echo', 'rehearses')")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(runs, 2 + 5, "each deliberate request made its own run");
}

#[tokio::test]
async fn a_retry_or_an_even_if_queued_start_never_joins_queued_work() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let again = || input(&Text { text: "again".into() });
    let first = rpc.start_job_with("echo", again()).await.run_id();
    finished(&database.pool, first, SOON).await;

    database.hold("echo").await;
    let queued = rpc.start_job_with("echo", again()).await;
    assert!(!matches!(queued, Started::Joined(_)), "{queued:?}");
    let retried: Done = rpc.call(Request::RunsRetry { id: first, preview: false }).await;
    let retried = retried.run_id.expect("a retry names the run it created");
    let started = rpc.start_job_with("echo", again().even_if_queued()).await;
    assert!(!matches!(started, Started::Joined(_)), "{started:?}");
    let created = std::collections::BTreeSet::from([queued.run_id(), retried, started.run_id()]);
    assert_eq!(created.len(), 3, "{created:?}");
    let queued_runs: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run WHERE job_name = 'echo'")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(queued_runs, 3, "the queued run, the retry and the start");
}
