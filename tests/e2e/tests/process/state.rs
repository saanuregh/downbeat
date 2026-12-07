//! The definition's state (spec 1.5): built lazily, at most once per process, only in a process
//! that calls a task taking it; a build that fails fails that call as an error.

use crate::support;

use std::collections::BTreeSet;
use std::sync::atomic::Ordering;

use downbeat::InAppClient;
use downbeat_e2e::{
    STATE_BUILDS, STATE_BUILDS_DIR, STATE_FAILS, ScheduleGroup, Text, definition, echo, reads_the_state,
};
use support::{App, Database, SOON, e2e_app_with, finished};

/// The processes that built the state, one file each, named by the process id with a count after it.
fn builders(dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("built-"))
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn the_state_is_built_only_in_a_process_that_calls_a_task_taking_it() {
    let database = Database::fresh().await;
    let dir = std::env::temp_dir().join(format!("state-builds-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let recorded = [(STATE_BUILDS_DIR, dir.to_str().unwrap())];

    let (ok, printed) = e2e_app_with(&["check"], &recorded);
    assert!(ok, "{printed}");
    let (ok, printed) = e2e_app_with(&["run-once", "echo", "--input", r#"{"text":"a"}"#], &recorded);
    assert!(ok, "{printed}");
    assert_eq!(builders(&dir), Vec::<String>::new(), "check and a run-once of a task without state build none");

    // In this process, the in-app client and the test kit build the registry but not the state.
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    downbeat::testing::check(definition()).unwrap();
    downbeat::testing::Schedules::of(definition()).unwrap();
    assert_eq!(STATE_BUILDS.load(Ordering::SeqCst), 0, "building the registry builds no state");

    let server = App::logging_with_env(&database, &["server"], ScheduleGroup::Base, &recorded);
    server.wait_until_logged("server started").await;
    let worker =
        App::with_env(&database, &["worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "default=2"), recorded[0]]);
    let plain = client.start(echo, Text { text: "no state".into() }).await.unwrap().run_id();
    assert_eq!(finished(&database.pool, plain, SOON).await.status, "succeeded");
    assert_eq!(
        builders(&dir),
        Vec::<String>::new(),
        "the server, and a child calling a task without state, build none"
    );

    let mut built_in = BTreeSet::new();
    for _ in 0..2 {
        let run = client.start(reads_the_state, ()).await.unwrap().run_id();
        let done = finished(&database.pool, run, SOON).await;
        assert_eq!(done.status, "succeeded", "{}", done.reason);
        built_in.insert(done.output.unwrap().as_u64().unwrap());
    }
    let expected: Vec<String> = built_in.iter().map(|pid| format!("built-{pid}-1")).collect();
    assert_eq!(builders(&dir), expected, "each child that called the task built the state once, before its call");
    assert_eq!(built_in.len(), 2, "each run had a child of its own");

    let (ok, printed) = e2e_app_with(&["run-once", "reads_the_state"], &recorded);
    assert!(ok, "{printed}");
    assert_eq!(builders(&dir).len(), 3, "run-once builds the state when it calls a task taking it");

    drop((server, worker));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn a_state_that_cannot_be_built_fails_the_call_as_an_error() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::with_env(
        &database,
        &["server", "worker"],
        ScheduleGroup::Base,
        &[("DOWNBEAT_QUEUES", "default=2"), (STATE_FAILS, "the warehouse is closed")],
    );

    let needs = client.start(reads_the_state, ()).await.unwrap().run_id();
    let done = finished(&database.pool, needs, SOON).await;
    assert_eq!((done.status.as_str(), done.failed_because.as_deref()), ("failed", Some("error")));
    assert!(done.reason.contains("the warehouse is closed"), "{}", done.reason);

    let other = client.start(echo, Text { text: "unaffected".into() }).await.unwrap().run_id();
    assert_eq!(finished(&database.pool, other, SOON).await.status, "succeeded", "other tasks still run");
}
