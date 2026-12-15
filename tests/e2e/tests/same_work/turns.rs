//! Turns: the same work never runs twice at once, nor two runs for one `one_at_a_time_per` value, and a run
//! keeps its turn through a wait, a lost worker and an interruption. Two tries of one task with the
//! same input never run at once, whatever their dates, and a run that only waits holds up no other
//! date.

use crate::support;

use std::time::Duration;

use downbeat::InAppClient;
use downbeat_e2e::runtime_tasks::*;
use downbeat_e2e::*;
use jiff::Timestamp;
use jiff::civil::Date;
use support::rpc::{input, local_rpc, queued_because};
use support::{App, Database, Finished, SOON, eventually, finished};
use uuid::Uuid;

const LONG: Duration = Duration::from_secs(60);

async fn started_at(pool: &sqlx::PgPool, run: Uuid) -> (Timestamp, Timestamp) {
    let (started, finished): (jiff_sqlx::Timestamp, jiff_sqlx::Timestamp) =
        sqlx::query_as("SELECT started_at, finished_at FROM downbeat.run_history WHERE run_id = $1")
            .bind(run)
            .fetch_one(pool)
            .await
            .unwrap();
    (started.to_jiff(), finished.to_jiff())
}

/// The second run, which shared the first's turn, started only after the first finished.
async fn ran_after(pool: &sqlx::PgPool, first: &Finished, second: &Finished) {
    let (_, first_finished) = started_at(pool, first.run_id).await;
    let (second_started, _) = started_at(pool, second.run_id).await;
    assert!(
        second_started >= first_finished,
        "the second run started at {second_started}, before the first finished at {first_finished}"
    );
}

/// Work for the one account every `single` run in these tests shares.
fn one_account(seconds: u64) -> AccountWork {
    AccountWork { account: "one".into(), seconds }
}

async fn wait_started(pool: &sqlx::PgPool, run: Uuid) {
    eventually(pool, &format!("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{run}' AND calls > 0)"), SOON)
        .await;
}

#[tokio::test]
async fn a_run_keeps_its_turn_while_it_waits_as_not_ready() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);
    let missing = std::env::temp_dir().join(format!("turn-{}", Uuid::new_v4()));
    let present = std::env::temp_dir().join(format!("turn-{}", Uuid::new_v4()));
    std::fs::write(&present, "here").unwrap();

    let in_lane = |path: &std::path::Path| InLane { lane: "files".into(), text: path.display().to_string() };
    let first = client.start(waits_its_turn_for_file, in_lane(&missing)).await.unwrap();
    eventually(
        &database.pool,
        &format!(
            "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{}' AND calls > 0 AND queued_because = 'not_ready')",
            first.run_id()
        ),
        SOON,
    )
    .await;
    let second = client.start(waits_its_turn_for_file, in_lane(&present)).await.unwrap();
    tokio::time::sleep(Duration::from_secs(4)).await;
    let calls: i32 = sqlx::query_scalar("SELECT calls FROM downbeat.run WHERE run_id = $1")
        .bind(second.run_id())
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(calls, 0, "the second run started while the first waited");

    std::fs::write(&missing, "here").unwrap();
    let first = finished(&database.pool, first.run_id(), SOON).await;
    let second = finished(&database.pool, second.run_id(), SOON).await;
    let _ = std::fs::remove_file(&missing);
    let _ = std::fs::remove_file(&present);
    assert_eq!((first.status.as_str(), second.status.as_str()), ("succeeded", "succeeded"));
    ran_after(&database.pool, &first, &second).await;
}

#[tokio::test]
async fn a_run_keeps_its_turn_when_its_worker_is_lost() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let lost = App::start(&database);

    let first = client.start(single, one_account(6)).await.unwrap().run_id();
    wait_started(&database.pool, first).await;
    let second = client.start(single, one_account(1)).await.unwrap().run_id();
    lost.kill();
    let _app = App::start(&database);

    let first = finished(&database.pool, first, LONG).await;
    let second = finished(&database.pool, second, LONG).await;
    assert_eq!(first.failures, 1, "the lost call is a failed attempt: {}", first.reason);
    assert_eq!((first.status.as_str(), second.status.as_str()), ("succeeded", "succeeded"));
    ran_after(&database.pool, &first, &second).await;
}

#[tokio::test]
async fn a_run_keeps_its_turn_when_it_is_interrupted() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let stopping = App::start(&database);

    // Longer than the app's ten seconds to stop, so the run is interrupted.
    let first = client.start(single, one_account(15)).await.unwrap().run_id();
    wait_started(&database.pool, first).await;
    let second = client.start(single, one_account(1)).await.unwrap().run_id();
    stopping.stop();
    let _app = App::start(&database);

    let first = finished(&database.pool, first, LONG).await;
    let second = finished(&database.pool, second, LONG).await;
    assert_eq!(first.interruptions, 1, "{}", first.reason);
    assert_eq!((first.status.as_str(), second.status.as_str()), ("succeeded", "succeeded"));
    ran_after(&database.pool, &first, &second).await;
}

/// Whether two finished runs of `task` that match the SQL condition `which` (on `x` and `y`) ran
/// at the same time.
async fn overlapped(database: &Database, task: &str, which: &str) -> bool {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT EXISTS (SELECT 1 FROM downbeat.run_history x, downbeat.run_history y
          WHERE x.task_name = $1 AND y.task_name = $1 AND x.run_id < y.run_id AND ({which})
            AND x.started_at < y.finished_at AND y.started_at < x.finished_at)"
    )))
    .bind(task)
    .fetch_one(&database.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn the_same_work_started_twice_on_purpose_runs_in_turn() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let input = Seconds { seconds: 1 };
    let a = client.start(sleeps, input.clone()).await.unwrap();
    let b = client.start(sleeps, input).even_if_queued().await.unwrap();
    assert_ne!(a.run_id(), b.run_id());
    for run in [a.run_id(), b.run_id()] {
        assert_eq!(finished(&database.pool, run, SOON).await.status, "succeeded");
    }
    assert!(!overlapped(&database, "sleeps", "true").await, "the same input ran twice at once");
}

#[tokio::test]
async fn one_at_a_time_per_keeps_runs_for_one_value_apart_and_lets_others_run() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let work = |account: &str, seconds| AccountWork { account: account.into(), seconds };
    let runs = [
        client.start(per_account, work("a", 2)).await.unwrap(),
        client.start(per_account, work("b", 2)).await.unwrap(),
        client.start(per_account, work("a", 1)).await.unwrap(),
    ];
    for run in &runs {
        assert_eq!(finished(&database.pool, run.run_id(), SOON).await.status, "succeeded");
    }
    let same_account = "x.input->>'account' = y.input->>'account'";
    assert!(!overlapped(&database, "per_account", same_account).await, "two runs for account a overlapped");
    let other_account = "x.input->>'account' <> y.input->>'account'";
    assert!(overlapped(&database, "per_account", other_account).await, "account b waited for account a");
}

#[tokio::test]
async fn a_linked_run_has_no_turn_until_it_is_prepared() {
    let database = Database::fresh().await;
    database.hold("shout").await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);
    let parent = client.start(echo, Text { text: "quiet".into() }).await.unwrap();
    finished(&database.pool, parent.run_id(), SOON).await;
    support::eventually(&database.pool, "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE task_name = 'shout')", SOON)
        .await;
    let (turn_key, input): (Option<String>, Option<serde_json::Value>) =
        sqlx::query_as("SELECT turn_key, input FROM downbeat.run WHERE task_name = 'shout'")
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!((turn_key, input), (None, None), "its input, and so its turn, come from its parents when it runs");
}

#[tokio::test]
async fn a_run_whose_turn_is_taken_waits_uncounted_and_never_overlaps() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    // A linked run has no turn key until it is prepared, so both are claimed and one finds its
    // turn taken only when its function would start.
    for text in ["first", "second"] {
        client.start(lines_up, Text { text: text.into() }).await.unwrap();
    }
    eventually(
        &database.pool,
        "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE task_name = 'in_turn' AND queued_because = 'waiting_turn')",
        SOON,
    )
    .await;
    let waiting: Uuid = sqlx::query_scalar(
        "SELECT run_id FROM downbeat.run WHERE task_name = 'in_turn' AND queued_because = 'waiting_turn'",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    let (failures, run_at_in_past): (i16, bool) =
        sqlx::query_as("SELECT failures, run_at <= now() FROM downbeat.run WHERE run_id = $1")
            .bind(waiting)
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!(failures, 0, "a taken turn is not a failure");
    assert!(run_at_in_past, "a run waiting its turn goes back with no delay");

    let done = finished(&database.pool, waiting, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!((done.failures, done.calls, done.interruptions), (0, 1, 0), "nothing was counted");
    eventually(
        &database.pool,
        "SELECT count(*) = 2 FROM downbeat.run_history WHERE task_name = 'in_turn' AND status = 'succeeded'",
        SOON,
    )
    .await;
    let overlap: bool = sqlx::query_scalar(
        "SELECT a.started_at < b.finished_at AND b.started_at < a.finished_at
           FROM downbeat.run_history a, downbeat.run_history b
          WHERE a.task_name = 'in_turn' AND b.task_name = 'in_turn' AND a.run_id < b.run_id",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert!(!overlap, "the two runs of the same work ran at the same time");
}

#[tokio::test]
async fn a_run_whose_turn_was_taken_is_prepared_again_on_its_next_claim() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);
    let base = std::env::temp_dir().join(format!("turns-{}", Uuid::new_v4())).display().to_string();

    // Linked runs have no turn key until prepared, so both are claimed and one finds its turn
    // taken when its function would start.
    for side in ["a", "b"] {
        client.start(relays, Text { text: format!("{base}-{side}") }).await.unwrap();
    }
    eventually(
        &database.pool,
        "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE task_name = 'takes_turns_slowly' AND queued_because = 'waiting_turn')",
        SOON,
    )
    .await;
    let (waiting, text): (Uuid, String) = sqlx::query_as(
        "SELECT run_id, input->>'text' FROM downbeat.run
          WHERE task_name = 'takes_turns_slowly' AND queued_because = 'waiting_turn'",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();

    let done = finished(&database.pool, waiting, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    let tested = std::fs::read_to_string(format!("{text}.conditions")).unwrap().lines().count();
    for side in ["a", "b"] {
        let _ = std::fs::remove_file(format!("{base}-{side}.conditions"));
    }
    assert!(tested >= 2, "the run that waited its turn was prepared {tested} time(s)");
}

fn day(text: &str) -> Date {
    text.parse().unwrap()
}

#[tokio::test]
async fn tries_of_one_task_and_input_for_two_dates_never_run_at_once() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let rpc = local_rpc(&database).await;

    // `in_turn` follows `lines_up` with the same input whatever its parent's, and a linked run has
    // no input until it is prepared, so both are claimed and one finds the other's try running only
    // when its function would start.
    for date in [day("2030-01-03"), day("2030-01-04")] {
        rpc.start_task_with("lines_up", input(Text { text: "x".into() }).for_date(date)).await;
    }
    let waiting_turn =
        "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE task_name = 'in_turn' AND queued_because = 'waiting_turn')";
    eventually(pool, waiting_turn, SOON).await;
    let (waiting, failures): (Uuid, i16) = sqlx::query_as(
        "SELECT run_id, failures FROM downbeat.run WHERE task_name = 'in_turn' AND queued_because = 'waiting_turn'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(failures, 0, "a taken turn is not a failure");

    let done = finished(pool, waiting, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!((done.failures, done.calls, done.interruptions), (0, 1, 0), "nothing was counted");
    eventually(
        pool,
        "SELECT count(DISTINCT for_date) = 2 FROM downbeat.run_history WHERE task_name = 'in_turn' AND status = 'succeeded'",
        SOON,
    )
    .await;
    assert!(!overlapped(&database, "in_turn", "true").await, "two dates' tries of the same input ran at once");
}

#[tokio::test]
async fn a_run_waiting_after_not_ready_does_not_hold_up_another_date() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let rpc = local_rpc(&database).await;
    let told = std::env::temp_dir().join(format!("turns-{}", Uuid::new_v4()));
    let waits = Text { text: told.display().to_string() };

    // It waits a minute after saying it is not ready.
    let first = rpc.start_task_with("not_ready_when_told", input(&waits).for_date(day("2030-01-03"))).await.run_id();
    wait_started(pool, first).await;
    std::fs::write(&told, "now").unwrap();
    let not_ready = |run: Uuid| {
        format!(
            "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{run}' AND calls > 0 AND queued_because = 'not_ready')"
        )
    };
    eventually(pool, &not_ready(first), SOON).await;

    let second = rpc.start_task_with("not_ready_when_told", input(&waits).for_date(day("2030-01-04"))).await.run_id();
    eventually(pool, &not_ready(second), SOON).await;
    let _ = std::fs::remove_file(&told);
    let first_waits: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(not_ready(first))).fetch_one(pool).await.unwrap();
    assert!(first_waits, "the other date's try ran while the first run waited");
}

#[tokio::test]
async fn a_retry_waits_while_another_date_s_try_of_the_same_input_runs() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let rpc = local_rpc(&database).await;
    let file = std::env::temp_dir().join(format!("turns-{}", Uuid::new_v4()));
    let text = Text { text: file.display().to_string() };

    // The first fails at once and is retried a second later; the second's try takes three seconds.
    let first = rpc.start_task_with("fails_once_per_file", input(&text).for_date(day("2030-01-03"))).await.run_id();
    eventually(
        pool,
        &format!("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{first}' AND failures = 1)"),
        SOON,
    )
    .await;
    let second = rpc.start_task_with("fails_once_per_file", input(&text).for_date(day("2030-01-04"))).await.run_id();
    wait_started(pool, second).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while queued_because(&rpc, first).await != "waiting_turn" {
        assert!(tokio::time::Instant::now() < deadline, "the due retry was not shown waiting its turn");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let first = finished(pool, first, SOON).await;
    let second = finished(pool, second, SOON).await;
    let _ = std::fs::remove_file(&file);
    assert_eq!((first.status.as_str(), second.status.as_str()), ("succeeded", "succeeded"), "{}", first.reason);
    assert_eq!(first.failures, 1);
    let (retried_at, second_ended): (jiff_sqlx::Timestamp, jiff_sqlx::Timestamp) = sqlx::query_as(
        "SELECT (f.call_log->-1->>'started_at')::timestamptz, (s.call_log->-1->>'ended_at')::timestamptz
           FROM downbeat.run_history f, downbeat.run_history s WHERE f.run_id = $1 AND s.run_id = $2",
    )
    .bind(first.run_id)
    .bind(second.run_id)
    .fetch_one(pool)
    .await
    .unwrap();
    let (retried_at, second_ended) = (retried_at.to_jiff(), second_ended.to_jiff());
    assert!(
        retried_at >= second_ended,
        "the retry started at {retried_at}, before the other date's try ended at {second_ended}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_starts_of_the_same_work_deduplicate_to_one_run() {
    let database = Database::fresh().await;
    database.hold("echo").await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();

    let mut starts = tokio::task::JoinSet::new();
    for _ in 0..16 {
        let client = client.clone();
        starts.spawn(async move { client.start(echo, Text { text: "same-work".into() }).await.unwrap() });
    }
    let mut ids = std::collections::HashSet::new();
    let mut created = 0usize;
    let mut joined = 0usize;
    while let Some(result) = starts.join_next().await {
        match result.unwrap() {
            downbeat::Started::New(id) => {
                ids.insert(id);
                created += 1;
            }
            downbeat::Started::Joined(id) => {
                ids.insert(id);
                joined += 1;
            }
            other @ downbeat::Started::Repeated(_) => panic!("unexpected start outcome: {other:?}"),
        }
    }
    assert_eq!(ids.len(), 1, "all 16 concurrent starts must resolve to one run: {ids:?}");
    assert_eq!((created, joined), (1, 15));
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run WHERE task_name = 'echo'")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(rows, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_runs_in_the_same_turn_never_overlap() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app =
        App::with_env(&database, &["server", "worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "default=4")]);
    let dir = std::env::temp_dir().join(format!("turn-stress-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();

    let mut runs = Vec::new();
    for n in 0..6 {
        let file = dir.join(format!("file-{n}"));
        std::fs::write(&file, "ready").unwrap();
        let id = client
            .start(waits_its_turn_for_file, InLane { lane: "shared-lane".into(), text: file.display().to_string() })
            .await
            .unwrap()
            .run_id();
        runs.push(id);
    }
    for run in &runs {
        let done = finished(&database.pool, *run, SOON).await;
        assert_eq!(done.status, "succeeded", "{}", done.reason);
    }
    let _ = std::fs::remove_dir_all(&dir);
    let spans: Vec<(jiff_sqlx::Timestamp, jiff_sqlx::Timestamp)> = sqlx::query_as(
        "SELECT started_at, finished_at FROM downbeat.run_history
          WHERE task_name = 'waits_its_turn_for_file' ORDER BY started_at",
    )
    .fetch_all(&database.pool)
    .await
    .unwrap();
    let mut spans: Vec<(Timestamp, Timestamp)> = spans.into_iter().map(|(s, e)| (s.to_jiff(), e.to_jiff())).collect();
    assert_eq!(spans.len(), 6);
    spans.sort_by_key(|(start, _)| *start);
    for pair in spans.windows(2) {
        assert!(pair[1].0 >= pair[0].1, "two runs in the same lane overlapped: {:?} and {:?}", pair[0], pair[1]);
    }
}

/// Deterministic xorshift64 PRNG for reproducible chaos sequences.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range(&mut self, upper: usize) -> usize {
        usize::try_from(self.next() % u64::try_from(upper).unwrap()).unwrap()
    }
}

/// Drives a seeded mix of starts (with dedup and shared lanes), cancels, retries, sweeps, and
/// prunes against real Postgres, then checks global spec invariants across all finished runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn seeded_chaos_operations_preserve_engine_invariants() {
    let seed: u64 =
        std::env::var("DOWNBEAT_CHAOS_SEED").ok().and_then(|s| s.parse().ok()).unwrap_or(0x5EED_CAFE_1234_5678);
    let mut rng = Rng(seed);
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let dir = std::env::temp_dir().join(format!("chaos-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();

    let mut started_ids = std::collections::HashSet::new();
    let mut all_ids = Vec::new();
    let mut lane_seq = 0usize;

    for step in 0..24 {
        match rng.range(7) {
            0 => {
                // Rule 1 dedup target: only 3 distinct echo inputs so starts collide.
                let key = format!("echo-{}", rng.range(3));
                let id = client.start(echo, Text { text: key }).await.unwrap().run_id();
                if started_ids.insert(id) {
                    all_ids.push(id);
                }
            }
            1 | 2 => {
                // Rule 2 turn serialization across two shared lanes.
                lane_seq += 1;
                let lane = if rng.range(2) == 0 { "chaos-a" } else { "chaos-b" };
                let file = dir.join(format!("item-{lane_seq}"));
                std::fs::write(&file, "ready").unwrap();
                let id = client
                    .start(waits_its_turn_for_file, InLane { lane: lane.into(), text: file.display().to_string() })
                    .await
                    .unwrap()
                    .run_id();
                if started_ids.insert(id) {
                    all_ids.push(id);
                }
            }
            3 => {
                // Failing task to exercise failure paths alongside successes.
                let id = client.start(panics, ()).await.unwrap().run_id();
                if started_ids.insert(id) {
                    all_ids.push(id);
                }
            }
            4 => {
                // Best-effort cancel of a previously started run (may already have ended).
                if !all_ids.is_empty() {
                    let target = all_ids[rng.range(all_ids.len())];
                    let _ = rpc.client.call(downbeat::rpc::Request::RunsCancel { id: target, preview: false }).await;
                }
            }
            5 => {
                // Best-effort retry of a previously started run (succeeds only if failed/cancelled).
                if !all_ids.is_empty() {
                    let target = all_ids[rng.range(all_ids.len())];
                    if let Ok(retried) = rpc.retry(target).await
                        && started_ids.insert(retried)
                    {
                        all_ids.push(retried);
                    }
                }
            }
            _ => {
                // Interleave reaper sweep and pruning while workers are active.
                let engine = downbeat::measure::Engine::new(definition()).unwrap();
                let _ = engine.sweep(&database.pool).await;
                downbeat::measure::prune(&database.pool, definition()).await.unwrap();
            }
        }
        if step % 6 == 5 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    eventually(&database.pool, "SELECT NOT EXISTS (SELECT 1 FROM downbeat.run)", Duration::from_secs(30)).await;
    let _ = std::fs::remove_dir_all(&dir);
    assert_chaos_invariants(&database.pool, seed, &started_ids).await;
}

async fn assert_chaos_invariants(pool: &sqlx::PgPool, seed: u64, started_ids: &std::collections::HashSet<Uuid>) {
    // Invariant 1: no run exists in both `run` and `run_history`.
    let in_both: i64 =
        sqlx::query_scalar("SELECT count(*) FROM downbeat.run r JOIN downbeat.run_history h ON h.run_id = r.run_id")
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(in_both, 0, "seed {seed}: run appeared in both run and run_history");

    // Invariant 2: every started run is accounted for in `run_history`.
    let history_ids: Vec<Uuid> =
        sqlx::query_scalar("SELECT run_id FROM downbeat.run_history").fetch_all(pool).await.unwrap();
    let history_set: std::collections::HashSet<Uuid> = history_ids.into_iter().collect();
    for id in started_ids {
        assert!(history_set.contains(id), "seed {seed}: started run {id} missing from run_history");
    }

    // Invariant 3: Rule 2 — zero overlapping runs within each shared lane.
    for lane in ["chaos-a", "chaos-b"] {
        let spans: Vec<(jiff_sqlx::Timestamp, jiff_sqlx::Timestamp)> = sqlx::query_as(
            "SELECT started_at, finished_at FROM downbeat.run_history
              WHERE task_name = 'waits_its_turn_for_file'
                AND input->>'lane' = $1
                AND started_at IS NOT NULL
              ORDER BY started_at",
        )
        .bind(lane)
        .fetch_all(pool)
        .await
        .unwrap();
        let mut spans: Vec<(Timestamp, Timestamp)> =
            spans.into_iter().map(|(s, e)| (s.to_jiff(), e.to_jiff())).collect();
        spans.sort_by_key(|(start, _)| *start);
        for pair in spans.windows(2) {
            assert!(pair[1].0 >= pair[0].1, "seed {seed}: lane {lane} overlapped: {:?} and {:?}", pair[0], pair[1]);
        }
    }

    // Invariant 4: every history row has a valid parent chain and consistent call count.
    let orphaned: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM downbeat.run_history h
          WHERE NOT EXISTS (SELECT 1 FROM downbeat.chain c WHERE c.chain_id = h.chain_id)",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(orphaned, 0, "seed {seed}: run_history row without chain");

    let bad_calls: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM downbeat.run_history WHERE calls < 0 OR jsonb_array_length(call_log) > calls",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(bad_calls, 0, "seed {seed}: call_log exceeded calls count");
}
