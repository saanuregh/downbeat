//! A run that waits goes back to the queue after `if_not_ready_wait` (spec 3.5, 4.4).

use crate::support;

use std::time::Duration;

use downbeat::InAppClient;
use downbeat_e2e::runtime_tasks::*;
use downbeat_e2e::*;
use support::{App, Database, SOON, eventually, execute, finished};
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
