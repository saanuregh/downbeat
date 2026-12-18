//! The simulator against the real engine: one small scenario played through both, comparing the
//! statuses and reasons each records. A schedule catches up after an outage, a run waits past its
//! `start_within`, a need is met and then not by a `done_within` success, and a backfill stops at
//! its failed date.

use crate::support;

use std::time::Duration;

use downbeat::Event;
use downbeat::InAppClient;
use downbeat::measure;
use downbeat::rpc::methods;
use downbeat::rpc::types::{BackfillRequest, BackfillState, Done, RunView};
use downbeat::testing::{Pause, Schedules, Simulator};
use downbeat_e2e::condition_tasks::{done_recently, needs_recent_success};
use downbeat_e2e::scheduling_tasks::fails_on_its_day;
use downbeat_e2e::{Number, ScheduleGroup, definition, definition_for, noop};
use jiff::civil::Date;
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use sqlx::PgPool;
use support::rpc::local_rpc;
use support::{Database, SOON, eventually, finished};
use uuid::Uuid;

use crate::support::schedules::{due_only, events, fire, latest_mark};

/// A run's status and reason, as both record them.
type Ended = (String, String);

fn simulated(run: RunView) -> Ended {
    (run.status.to_string(), run.reason)
}

async fn engine_ended(pool: &PgPool, run: Uuid) -> Ended {
    let done = finished(pool, run, SOON).await;
    (done.status, done.reason)
}

/// A simulator of the test product with this group's schedules, from `start`, in which only
/// `firing` fires: in the engine only it is due, and the others would make runs of their own, or
/// take its run over where they share its task.
fn simulator_firing_only(group: ScheduleGroup, firing: Option<&str>, start: Timestamp) -> Simulator {
    let mut sim = Simulator::stubbed(definition_for(group), start).unwrap();
    for other in Schedules::of(definition_for(group)).unwrap().names() {
        if Some(other.as_str()) != firing {
            sim.pause(Pause::schedule(other)).unwrap();
        }
    }
    sim
}

/// A schedule every ten minutes catches up after 35 minutes without a server: the newest
/// occurrence makes a run, the three before it are reported dropped.
async fn catches_up_in_both(pool: &PgPool) {
    measure::register_schedules(pool, definition_for(ScheduleGroup::Firing)).await.unwrap();
    let latest = latest_mark().await;
    let watermark = latest - SignedDuration::from_mins(35);
    due_only(pool, &["on_the_clock_every_ten_minutes"], watermark).await;
    fire(pool, ScheduleGroup::Firing).await;
    let fired_at = Timestamp::now();
    let engine_runs: Vec<(Timestamp, Timestamp, String)> =
        sqlx::query_as::<_, (jiff_sqlx::Timestamp, jiff_sqlx::Timestamp, String)>(
            "SELECT due_at, expires_at, status FROM downbeat.run WHERE finished_at IS NULL AND schedule = 'on_the_clock_every_ten_minutes'",
        )
        .fetch_all(pool)
        .await
        .unwrap()
        .into_iter()
        .map(|(due, expires, status)| (due.to_jiff(), expires.to_jiff(), status))
        .collect();
    let engine_dropped = events(pool, "on_the_clock_every_ten_minutes", "occurrences_dropped").await;

    let mut sim = simulator_firing_only(ScheduleGroup::Firing, Some("on_the_clock_every_ten_minutes"), watermark);
    sim.set_workers_online(false);
    sim.set_server_online(false);
    sim.advance_to(fired_at).await;
    sim.set_server_online(true);
    sim.run_until_idle().await;
    let sim_runs: Vec<(Timestamp, Timestamp, String)> = sim
        .runs()
        .iter()
        .filter(|run| run.schedule.as_deref() == Some("on_the_clock_every_ten_minutes"))
        .map(|run| (run.due_at, sim.record(run.run_id).unwrap().expires_at, run.status.to_string()))
        .collect();
    let sim_dropped: Vec<Value> = sim
        .events()
        .iter()
        .filter_map(|event| match &event.event {
            Event::OccurrencesDropped { schedule, count, at_least, quiet, first, last }
                if schedule == "on_the_clock_every_ten_minutes" =>
            {
                Some(json!({ "event": "occurrences_dropped", "schedule": schedule, "count": count,
                             "at_least": at_least, "quiet": quiet, "first": first, "last": last }))
            }
            _ => None,
        })
        .collect();
    assert_eq!(engine_runs.len(), 1, "{engine_runs:?}");
    assert_eq!(sim_runs, engine_runs, "the caught-up run");
    assert_eq!(sim_dropped, engine_dropped, "the dropped occurrences");
}

#[tokio::test]
async fn simulator_matches_the_engine() {
    let database = Database::fresh().await;
    let pool = &database.pool;

    catches_up_in_both(pool).await;

    // A run no worker starts expires once its task's `start_within` (a day) has passed.
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let waiting = client.start(noop, Number { n: 1 }).await.unwrap().run_id();
    let due_at: jiff_sqlx::Timestamp = sqlx::query_scalar(
        "UPDATE downbeat.run SET created_at = created_at - interval '1 day 1 second',
                due_at = due_at - interval '1 day 1 second',
                expires_at = expires_at - interval '1 day 1 second' WHERE run_id = $1
         RETURNING due_at",
    )
    .bind(waiting)
    .fetch_one(pool)
    .await
    .unwrap();
    measure::Engine::new(definition()).unwrap().sweep(pool).await;
    let engine_expired = engine_ended(pool, waiting).await;

    let mut sim = simulator_firing_only(ScheduleGroup::Base, None, due_at.to_jiff());
    sim.set_workers_online(false);
    let simulated_waiting = sim.start(noop, Number { n: 1 }).await.unwrap().run_id();
    sim.advance_by(Duration::from_secs(86_401)).await;
    assert_eq!(simulated(sim.run(simulated_waiting).unwrap()), engine_expired, "the run past its start_within");
    sim.set_workers_online(true);

    // A need of a success within four seconds: met just after one, not met once it is older.
    let rpc = local_rpc(&database).await;
    let done = client.start(done_recently, ()).await.unwrap().run_id();
    let mut engine_needs = vec![engine_ended(pool, done).await];
    let met = client.start(needs_recent_success, Number { n: 1 }).await.unwrap().run_id();
    engine_needs.push(engine_ended(pool, met).await);
    sqlx::query("UPDATE downbeat.run SET finished_at = finished_at - interval '10 seconds' WHERE run_id = $1")
        .bind(done)
        .execute(pool)
        .await
        .unwrap();
    let unmet = client.start(needs_recent_success, Number { n: 2 }).await.unwrap().run_id();
    engine_needs.push(engine_ended(pool, unmet).await);

    let mut sim_needs = Vec::new();
    for started in [sim.start(done_recently, ()).await, sim.start(needs_recent_success, Number { n: 1 }).await] {
        let run = started.unwrap().run_id();
        sim.run_until_idle().await;
        sim_needs.push(simulated(sim.run(run).unwrap()));
    }
    sim.advance_by(Duration::from_secs(10)).await;
    let simulated_unmet = sim.start(needs_recent_success, Number { n: 2 }).await.unwrap().run_id();
    sim.run_until_idle().await;
    sim_needs.push(simulated(sim.run(simulated_unmet).unwrap()));
    assert_eq!(sim_needs, engine_needs, "done_recently, then the need met, then not met");

    // A backfill over two of the task's dates stops at the first, whose run fails.
    let (from, to): (Date, Date) = ("2030-01-01".parse().unwrap(), "2030-03-31".parse().unwrap());
    let request = BackfillRequest::new("fails_on_its_day", from, to);
    let started: Done = rpc.call(methods::BackfillsStart { request }).await;
    let backfill = started.id.expect("a backfill's id");
    let stopped = format!("SELECT state <> 'running' FROM downbeat.backfill WHERE backfill_id = {backfill}");
    eventually(pool, &stopped, SOON).await;
    let engine_state: String = sqlx::query_scalar("SELECT state FROM downbeat.backfill WHERE backfill_id = $1")
        .bind(backfill)
        .fetch_one(pool)
        .await
        .unwrap();
    let engine_backfill_runs: Vec<Ended> = sqlx::query_as(
        "SELECT status, reason FROM downbeat.run WHERE finished_at IS NOT NULL AND task_name = 'fails_on_its_day' ORDER BY created_at",
    )
    .fetch_all(pool)
    .await
    .unwrap();

    sim.use_real(fails_on_its_day);
    let simulated_backfill = sim.backfill(fails_on_its_day, from..=to).await.unwrap();
    let ended = sim
        .advance_until(|sim| sim.backfill_state(simulated_backfill) != BackfillState::Running, Duration::from_secs(60))
        .await;
    assert!(ended, "the simulated backfill ended");
    assert_eq!(sim.backfill_state(simulated_backfill).to_string(), engine_state);
    let sim_backfill_runs: Vec<Ended> = sim.runs_of(fails_on_its_day).into_iter().map(simulated).collect();
    assert_eq!(sim_backfill_runs, engine_backfill_runs, "the backfill's runs");
    drop(rpc);
}
