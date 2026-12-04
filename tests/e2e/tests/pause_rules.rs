//! The RPC's pause rules: what a pause must say, the pauses resource and the pauses the lists show.

use crate::support;

use downbeat::rpc::types::{Done, ErrorCode, JobView, Page, PauseKind, PauseRequest, Preview, QueueView};
use downbeat::rpc::{Code, Request};
use serde_json::{Value, json};
use support::Database;
use support::rpc::{keyed_rpc, local_rpc, local_rpc_in, pause, refusal, resume};

/// Every kind of pause, and the name each test pauses.
const TARGETS: [(PauseKind, Option<&str>); 4] = [
    (PauseKind::Schedule, Some("report")),
    (PauseKind::Job, Some("echo")),
    (PauseKind::Queue, Some("default")),
    (PauseKind::All, None),
];

fn maintenance() -> PauseRequest {
    PauseRequest::new("maintenance").until_resumed()
}

async fn pause_rows(database: &Database) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM downbeat.pause").fetch_one(&database.pool).await.unwrap()
}

#[tokio::test]
async fn a_caller_pauses_and_resumes_everything_and_a_queue() {
    let database = Database::fresh().await;
    let rpc = keyed_rpc(&database).await;

    let preview = Request::PausesPut { kind: PauseKind::All, name: None, request: maintenance(), preview: true };
    let _: Preview = rpc.call(preview).await;
    let _: Done = rpc.call(pause(PauseKind::All, None, maintenance())).await;
    let _: Done = rpc.call(pause(PauseKind::Queue, Some("default"), maintenance())).await;
    let listed: Page<Value> = rpc.call(Request::PausesList { limit: None, cursor: None }).await;
    let kinds: Vec<&Value> = listed.items.iter().map(|item| &item["kind"]).collect();
    assert_eq!(kinds, [&json!("all"), &json!("queue")]);
    let _: Done = rpc.call(resume(PauseKind::All, None)).await;
    let _: Done = rpc.call(resume(PauseKind::Queue, Some("default"))).await;
    assert_eq!(pause_rows(&database).await, 0);
}

#[tokio::test]
async fn a_pause_with_an_empty_note_or_an_end_in_the_past_is_refused() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let past = chrono::Utc::now() - chrono::TimeDelta::minutes(5);
    let refused = [
        PauseRequest::new("").until_resumed(),
        PauseRequest::new("   ").until_resumed(),
        PauseRequest::new("maintenance").until(past),
    ];
    for (kind, name) in TARGETS {
        for request in &refused {
            let error = rpc.refused(pause(kind, name, request.clone())).await;
            assert_eq!(
                refusal(&error),
                (Code::InvalidParams, Some(ErrorCode::BadRequest)),
                "{kind:?} {name:?} {request:?}: {error}"
            );
        }
    }
    assert_eq!(pause_rows(&database).await, 0);
}

#[tokio::test]
async fn pauses_are_one_resource() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let list = |limit, cursor| Request::PausesList { limit, cursor };

    for (kind, name) in TARGETS {
        let name = name.map(String::from);
        let previewed: Preview =
            rpc.call(Request::PausesPut { kind, name, request: maintenance(), preview: true }).await;
        assert!(!previewed.effects.is_empty(), "{kind:?}: a preview says what it would do");
    }
    let previewed_only: Page<Value> = rpc.call(list(None, None)).await;
    assert!(previewed_only.items.is_empty(), "a preview pauses nothing");

    for (kind, name) in TARGETS {
        let _: Done = rpc.call(pause(kind, name, maintenance())).await;
    }
    let first: Page<Value> = rpc.call(list(Some(3), None)).await;
    let cursor = first.next_cursor.clone().expect("a second page");
    let second: Page<Value> = rpc.call(list(Some(3), Some(cursor))).await;
    assert_eq!(second.next_cursor, None);
    let mut every_pause: Vec<(String, String, String)> = first
        .items
        .iter()
        .chain(&second.items)
        .map(|item| {
            let text = |value: &Value| value.as_str().unwrap().to_owned();
            (text(&item["kind"]), text(&item["name"]), text(&item["pause"]["note"]))
        })
        .collect();
    every_pause.sort();
    let note = || "maintenance".to_owned();
    assert_eq!(
        every_pause,
        [
            ("all".to_owned(), "all".to_owned(), note()),
            ("job".to_owned(), "echo".to_owned(), note()),
            ("queue".to_owned(), "default".to_owned(), note()),
            ("schedule".to_owned(), "report".to_owned(), note()),
        ]
    );

    for (kind, name) in TARGETS {
        let owned = name.map(String::from);
        let _: Preview = rpc.call(Request::PausesDelete { kind, name: owned, preview: true }).await;
        let _: Done = rpc.call(resume(kind, name)).await;
        let again = rpc.refused(resume(kind, name)).await;
        assert_eq!(refusal(&again), (Code::Conflict, Some(ErrorCode::Conflict)), "{kind:?} again: {again}");
    }
    let after_resuming: Page<Value> = rpc.call(list(None, None)).await;
    assert!(after_resuming.items.is_empty(), "every pause was lifted: {after_resuming:?}");
    let unknown_kind = r#"{"jsonrpc":"2.0","id":1,"method":"pauses.put","params":
        {"kind":"everything","name":"echo","request":{"note":"maintenance","until_resumed":true}}}"#;
    let (_, answer) = rpc.post_as_caller(unknown_kind).await;
    assert_eq!(answer["error"]["code"], -32_602, "an unknown kind: {answer}");
}

#[tokio::test]
async fn the_jobs_and_queues_lists_show_their_pauses() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let held = |note: &str| PauseRequest::new(note).until_resumed();
    let _: Done = rpc.call(pause(PauseKind::Job, Some("echo"), held("job held"))).await;
    let _: Done = rpc.call(pause(PauseKind::Queue, Some("default"), held("queue held"))).await;

    let jobs: Vec<JobView> = rpc.call(Request::JobsList {}).await;
    let queues: Vec<QueueView> = rpc.call(Request::QueuesList {}).await;

    let job_note = |name: &str| {
        let job = jobs.iter().find(|job| job.name == name).unwrap();
        job.paused.as_ref().map(|pause| pause.note.clone())
    };
    assert_eq!(job_note("echo").as_deref(), Some("job held"));
    assert_eq!(job_note("panics"), None, "another job is not paused");
    assert_eq!(rpc.job("echo").await.paused, jobs.iter().find(|job| job.name == "echo").unwrap().paused);
    let queue_note = |name: &str| {
        let queue = queues.iter().find(|queue| queue.name == name).unwrap();
        queue.paused.as_ref().map(|pause| pause.note.clone())
    };
    assert_eq!(queue_note("default").as_deref(), Some("queue held"));
    assert!(queues.iter().filter(|queue| queue.name != "default").all(|queue| queue.paused.is_none()), "{queues:?}");
}

// A pause's preview counts the occurrences it stops without listing them, and stops counting past
// ten thousand, so a long pause of a frequent schedule cannot exhaust the scheduler's memory.
#[tokio::test]
async fn a_year_long_pause_of_an_every_second_schedule_previews_a_capped_count() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, "schedules").await;
    let until = chrono::Utc::now() + chrono::TimeDelta::days(365);
    let request = PauseRequest::new("a long break").until(until);

    let preview: Preview = rpc
        .call(Request::PausesPut { kind: PauseKind::Schedule, name: Some("ticker".into()), request, preview: true })
        .await;

    let effect = &preview.effects[0];
    assert!(effect.contains("more than 10,000 occurrences would not run"), "{effect}");
}
