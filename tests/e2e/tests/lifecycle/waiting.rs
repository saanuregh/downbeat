//! A run that waits goes back to the queue after `if_not_ready_wait`, or, when a scheduled time can
//! join it, parks for the task's next scheduled time.

use crate::support;

use std::time::Duration;

use downbeat::InAppClient;
use downbeat_e2e::runtime_tasks::*;
use downbeat_e2e::scheduling_tasks::{waits_an_hour, waits_for_the_next_time};
use downbeat_e2e::*;
use support::rpc::local_rpc_with;
use support::{App, Database, SOON, eventually, execute, finished, until_run, utc_today};
use uuid::Uuid;

// 3.5 and 4.4: `not_ready` from a function, and exit 75 from a program step, go back to the queue as
// `not_ready` after the task's `if_not_ready_wait` (two seconds), with nothing counted.
#[tokio::test]
async fn a_wait_goes_back_to_the_queue_for_if_not_ready_wait() {
    let database = Database::fresh().await;
    for statement in [
        "CREATE TABLE public.waits (task text, delay float8, failures int2, state text)",
        "CREATE FUNCTION public.record_wait() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             INSERT INTO public.waits
                 VALUES (NEW.task_name, extract(epoch FROM NEW.run_at - now()), NEW.failures, NEW.status);
             RETURN NEW;
         END $$",
        "CREATE TRIGGER record_wait BEFORE UPDATE ON downbeat.run
             FOR EACH ROW WHEN (NEW.queued_because = 'not_ready' AND OLD.status = 'running')
             EXECUTE FUNCTION public.record_wait()",
    ] {
        execute(&database, statement).await;
    }
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);
    let base = std::env::temp_dir().join(format!("waits-{}", Uuid::new_v4())).display().to_string();

    let function = client.start(not_ready_for_two_seconds, Text { text: format!("{base}-f") }).await.unwrap().run_id();
    let program =
        client.start(exits_not_ready_for_two_seconds, Text { text: format!("{base}-c") }).await.unwrap().run_id();
    eventually(
        &database.pool,
        "SELECT count(DISTINCT task) = 2 AND count(*) >= 4 FROM public.waits",
        Duration::from_secs(30),
    )
    .await;
    for side in ["f", "c"] {
        std::fs::write(format!("{base}-{side}"), "here").unwrap();
    }
    for run in [function, program] {
        let done = finished(&database.pool, run, SOON).await;
        assert_eq!((done.status.as_str(), done.failures), ("succeeded", 0), "{}", done.reason);
    }
    for side in ["f", "c"] {
        std::fs::remove_file(format!("{base}-{side}")).unwrap();
    }

    let waits: Vec<(String, f64, i16, String)> =
        sqlx::query_as("SELECT task, delay, failures, state FROM public.waits")
            .fetch_all(&database.pool)
            .await
            .unwrap();
    for (task, delay, failures, state) in &waits {
        assert!((1.5..=2.6).contains(delay), "{task} waited {delay} s, not its two-second if_not_ready_wait");
        assert_eq!((*failures, state.as_str()), (0, "queued"), "{task}: back to the queue, nothing counted");
    }
}

// A start with no option, for the input a schedule makes, waits for the task's next scheduled time
// as a scheduled run does. A server's start leaves it parked, as its task still waits for the next
// scheduled time, and wakes a run an earlier build parked for a task that no longer does.
#[tokio::test]
async fn a_server_start_leaves_a_joinable_run_parked() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let client = InAppClient::connect(|| definition_for(ScheduleGroup::Firing), &database.url).await.unwrap();
    let lost_the_flag = client.start(waits_an_hour, ()).for_date(utc_today()).await.unwrap().run_id();
    // As a build whose `waits_an_hour` waited for its next scheduled time left it: called once, then
    // parked until its expiry.
    sqlx::query(
        "UPDATE downbeat.run SET calls = 1, queued_because = 'not_ready', run_at = expires_at WHERE run_id = $1",
    )
    .bind(lost_the_flag)
    .execute(pool)
    .await
    .unwrap();
    let _worker = App::with_env(&database, &["worker"], ScheduleGroup::Firing, &[("DOWNBEAT_QUEUES", "default=2")]);

    let run = client.start(waits_for_the_next_time, ()).for_date(utc_today()).await.unwrap().run_id();
    until_run(pool, run, "calls = 1 AND status = 'queued' AND queued_because = 'not_ready'").await;
    let parked = "SELECT run_at = expires_at FROM downbeat.run WHERE finished_at IS NULL AND run_id = $1";
    let is_parked = || sqlx::query_scalar::<_, bool>(parked).bind(run).fetch_one(pool);
    assert!(is_parked().await.unwrap(), "a plain start waits for the next scheduled time");

    let rpc = local_rpc_with(&database, &["server"], ScheduleGroup::Firing, &[]).await;
    // One statement wakes every run it wakes, so the other run's wake follows the server's look at both.
    until_run(pool, lost_the_flag, "run_at < expires_at").await;
    assert!(is_parked().await.unwrap(), "the server's start left the joinable run parked");

    // A start's preview says a start that would wait for the next scheduled time does.
    let waits = "If it is not ready, it waits for the task's next scheduled time.".to_owned();
    let plain = rpc.start("waits_for_the_next_time", &()).for_date(utc_today()).preview().await.unwrap();
    assert!(plain.effects.contains(&waits), "{:?}", plain.effects);
    let deliberate =
        rpc.start("waits_for_the_next_time", &()).for_date(utc_today()).ignore_conditions().preview().await.unwrap();
    assert!(!deliberate.effects.contains(&waits), "{:?}", deliberate.effects);
}
